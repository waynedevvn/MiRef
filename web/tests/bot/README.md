# User bot

`user-bot.mjs` plays two people editing one shared board at the same time through the real UI, and checks that
everybody ends up with the same board. Use it after sync changes and before a release, on one machine or across two.

What each user does, chosen at random by weight, with a 0.4–2 s pause between actions:

| Action | How | What the bot expects |
|---|---|---|
| add note | dock Note tool, click, type (Vietnamese via IME-style insert) | the owner has the text within 8 s |
| edit text | double-click inside a note's first line, type at the end | the owner has the new words within 8 s |
| move | click an image (skipped if something else on top took the click), drag | the owner moves it within 5 s (later = "slow", never = failure; locked items are skipped) |
| resize | drag the bottom-right handle | the owner's width changes |
| delete + undo | Delete, then Ctrl/Cmd+Z half the time | gone on the owner, back after undo |
| drop image | a generated PNG dropped on the canvas | the owner has the item and its bytes; the other user draws it |
| pan, zoom, fit all, undo/redo | wheel, Ctrl+wheel, Home, shortcuts | nothing breaks |

Every `CHECK_S` seconds both users stop, wait until nothing is unsent, press Home (fit all), and the bot compares the
owner with each page (same images, same relative places, every note text drawn) and with the desktop watcher's saved
board. Page errors and error toasts are recorded. Output: `OUT/report.json` plus screenshots per checkpoint.

## Run

One machine (two local browsers, local owner):

```bash
cd web
HOST_BIN=<target>/debug/miref-host PAGE_DIST=<e2e dist with dev links> DURATION_S=300 node tests/bot/user-bot.mjs
```

The page dist is the e2e build (`scripts/test_web_e2e.sh` makes one; a release build rejects localhost dev links).
`RELAY` defaults to the production relay.

Two machines (a two-machine setup):

- `HOST_BIN` = a wrapper that runs `miref-host` on the other machine over ssh (stdin/stdout pass through).
- `BROWSER_WS` = a Playwright `launchServer` endpoint on the other machine (tunnelled), so user B's browser runs there;
  the page port is reverse-tunnelled so that browser can load it.
- `DESKTOP_SSH="<ssh args> user@host"` starts the desktop app there as a third, watching guest; `DESKTOP_DUMP` is the
  path of the `dump_doc` tool (`cargo build -p ref-editor --example dump_doc`) on that machine.

`SEED` makes a run repeatable; `CHECK_S` sets the checkpoint interval (default 60).

- `GPU=1` launches the local browser with real GPU WebGL (ANGLE Metal). Headless Chromium otherwise draws with
  SwiftShader on the CPU, and the frame times then mean nothing. Give the remote `launchServer` the same flags
  (`--use-angle=metal --enable-gpu --ignore-gpu-blocklist`). The report shows each page's WebGL renderer.
- `REAL_ORIGIN=1` serves a release build under `https://miref.e18.us/` (requests routed to `PAGE_DIST`), because a
  release build only accepts real links.

`PROBE=<n>` measures edit latency cleanly instead of running random actions: each user types a token into its own
note n times, one at a time, and the other page reports the first frame that has it (page clocks, the other machine's
offset measured over ssh). It runs once idle and once while the owner adds a noise image every second.

The report also has the latency of each kind of edit (to the owner and to the other user: p50 / p95 / max / never),
open times, frame times and long tasks for each page, and CPU and RAM of the processes on the other machine.

## Measuring the guest mesh

Compare edit latency with and without the direct connections between guests. Run `PROBE=30` twice, both with the
same machines, relay and page build:

1. Normal: `PROBE=30 ... node tests/bot/user-bot.mjs`. The owner announces the mesh capability, so the two pages
   connect to each other.
2. Mesh off: the same command with the owner started with `MIREF_MESH=0`. Without the owner's lists the pages do
   not dial each other and edits go through the owner. Set `HOST_BIN` to a wrapper script that exports the
   variable and then runs `miref-host`; for the two-machine setup the wrapper exports it on the remote side, in the
   ssh command (`ssh host 'MIREF_MESH=0 exec miref-host "$@"' ...`). The pages are browsers and always have the mesh
   on; only the owner's setting changes the result.

Compare these (printed at the end and in `OUT/report.json`, field `probe`):

- `probe idle A>B`, `probe idle B>A`, `probe load A>B`, `probe load B>A`: `p50`, `p95`, `max` and `lost`. The mesh
  should lower `p50` of page-to-page edits (the plan expects roughly 200 ms down to 120-150 ms idle) and `p95`
  under load. `lost` should stay 0 in both runs.
- `latencySummary` (edit kinds to the owner and to the other user): the owner column should not get worse.

Run each twice or more: relay round trips vary from run to run.

The probe types into notes and reads the other page's scene. It does not check the people row or the other
guest's cursor; the web e2e test (`web/tests/e2e/mesh.spec.ts`) does.

## Keeper (plan Q2)

`KEEPER=1` runs the "Q2 qa-two-machines" steps of `docs/plans/2026-11-23-board-keeper.md` (code in
`keeper-run.mjs`). Everything that holds the board runs on this machine as test processes: a `miref-keeper serve` on a
temporary folder, registered on `RELAY` (so the other machine's browser reaches it through the relay), and the owner
`miref-host --role edit --keeper <its address>`. Page A is a local browser, page B the `BROWSER_WS` browser
(`KEEPER_PAGES=remote` puts both on the other machine). The pages open the edit link with `&keeper=<address>`, so the
page dist must be the e2e (dev-links) build: `scripts/build_web.sh` writes a release wasm without dev links into the same
`web/src/wasm`, and a dist built on it shows "not a miref board link" and never paints. Build a release wasm with dev
links (a `--dev` wasm is too slow to time anything):
`RUSTFLAGS="-C debug-assertions=on" wasm-pack build crates/miref-web --target web --release --out-dir web/src/wasm -- --features dev-links`
(after `source scripts/web_env.sh`), then `pnpm exec vite build --config tests/e2e/vite.config.ts --outDir <e2e dist>` in `web`.

```bash
cd web
T=<target>/release   # cargo build --release -p miref-host -p miref-keeper
KEEPER=1 GPU=1 HOST_BIN=$T/miref-host KEEPER_BIN=$T/miref-keeper PAGE_DIST=<e2e dist> \
  BROWSER_WS=ws://127.0.0.1:33700/miref DESKTOP_SSH="-o ControlPath=… user@host" PROBE=30 node tests/bot/user-bot.mjs
```

`DESKTOP_SSH` is only used for the clock offset and the other machine's CPU/RAM here (no desktop watcher is started).
The steps, each reported `PASS`, `FAIL` or `NOT RUN` with its numbers (field `keeper` in `OUT/report.json`; the keeper's
stderr is `OUT/keeper.log`):

1. The owner fills a new board up to `KEEPER_ITEMS` items with `KEEPER_IMAGES` images (default 200 / 50; the starter
   items count), `keep on`, waits for `kept` with every image.
2. The owner stops. Both pages open an edit link made after step 1 (so it carries `k=` and opens at the keeper at
   once): time to all items (`itemsMs`; `viewerMs` is when the viewer itself had
   started, so the debug wasm's start-up can be told apart), the note tool on, every image drawn after Home, the board
   the same as the owner's last `state`. Goal: items within 3 s of `viewerMs` (`itemsMs - viewerMs <= 3000`: the wasm
   viewer's own start-up is the same with or without a keeper, 2 s on an old Intel MacBook). `download` per page:
   image bytes/s from the first byte to the last file, the median file time and the median wait between a file and
   the next on a stream (round trip + per-image work; well above the probe's round trip = our overhead). The host's
   `state` has no table cell text, so the page texts of the owner's tables are learnt here (`tableTextsNotCompared`) and left out of later board comparisons.
3. `PROBE` page-to-page edits (idle phase only: the noise-image phase needs the owner), then random edits for
   `KEEPER_BOT_S` (default 300) with a checkpoint every `CHECK_S`. With the owner stopped, each page stands in for the
   owner in the other user's checks (board read from the page's scene, camera taken out), and checkpoints compare the
   two pages. Goal: p50 <= 400 ms, every checkpoint equal.
4. A second owner run without a way to the keeper adds a note. It is `--lan-only` (no relay at all) rather than a
   wrong `--keeper`, because an owner on the relay would be found by the pages. `miref-host --lan-only` keeps the
   connection setting saved by an earlier run on the same folder, so the bot saves `"syncConnection": "lan"` in its
   `library/settings.json` first (the normal starts set "internet" again).
5. The owner starts again with the keeper: times until its board equals the pages (plus the offline note) and until
   each page shows the offline note (goal: all within 5 s), then a full checkpoint. Pages have no doc hash; equality is
   the same images, places and texts.
6. `PROBE` with the owner online, and later the same probe with the owner started without `--keeper` and fresh pages
   opened without `keeper=`. Goal: p50 within 10 ms.
7. `remove-guest` for page B (found by its name "Bot B" in the owner's guest list) while A runs the bot for 60 s:
   time until B shows `denied`, a checkpoint of A against the owner, and the keeper's refusal counter.
8. A types a marker note; once it is on the owner and the board is kept again, `grep -r` over the keeper's data
   folder for the marker, a seed note and the offline note: none may be found.
9. A 20 s control window with nothing running, then 20 s with the owner `--lan-only`: the keeper's
   `connections_accepted_total` must not move in the second window. The keeper has no per-node connection log, so
   its metrics are the evidence.

At the end: the keeper's CPU seconds, RSS, data folder size and `bytes_sent_month` (also sampled after steps 1, 3 and
8). `KEEPER_STEPS=1` skips the long steps 3, 6 and 7 (and 9) for a quick check of the rest.

### Live run (Q3)

`KEEPER_ADDR=<node>@<relay>` runs the same steps against a keeper that is already running (a remote keeper)
instead of spawning `KEEPER_BIN`. There is no local data folder: the bot lists `boards/` over `ssh KEEPER_SSH`
(default `<ssh-user>@<host>`) before and after step 1 to find this run's board folder, step 8 greps that folder with sudo
(`KEEPER_DATA`, default `/var/lib/miref-keeper`), and metrics are `curl 127.0.0.1:KEEPER_METRICS/metrics` over the same
ssh (default port 9091). Resource samples report the keeper process's CPU/RSS, the size of this run's board folder
only, `stored_bytes`, `bytes_sent_month` and `disk_free_bytes`. Pages open the link without `keeper=` (a release wasm
reads it only from dev links), so they reach the keeper through the link's `k=` and the build's `DEFAULT_KEEPER`.
Step 9 runs only when `KEEPER_STEPS` lists it (its connection counter is shared with real users on a live keeper).

Pages use `REAL_ORIGIN=1`: they open the real `https://miref.e18.us/b/…` link, and requests to that origin are served
from `PAGE_DIST`. The live bundle has no `window.__miref` handle, so `PAGE_DIST` is the e2e build (entry with the
handle) around the live release wasm: copy the `web/src/wasm` that `scripts/build_web.sh` built for the deployed build
(check its sha256 against `https://miref.e18.us/web/<build>/assets/miref_web_bg-*.wasm`), then
`pnpm exec vite build --config tests/e2e/vite.config.ts --outDir <dist>`. Step 2 also opens the link once on the real
site without routing (its own boot page and bundle; it types the name "Bot live") and reports `liveSite`: painted
time, state, build and the note tool.

```bash
cd web
KEEPER=1 REAL_ORIGIN=1 GPU=1 KEEPER_ADDR=<node>@https://your-relay.example:8443 KEEPER_SSH=<ssh-target> \
  HOST_BIN=<target>/release/miref-host PAGE_DIST=<e2e dist> KEEPER_STEPS=1,2,5,8 KEEPER_ITEMS=60 KEEPER_IMAGES=10 \
  node tests/bot/user-bot.mjs
```

Afterwards remove the run's board (its id is printed last and saved as `keeper.runBoards` in the report):
`ssh <ssh-user>@<host> sudo -u miref-keeper miref-keeper rm <keep id> --data /var/lib/miref-keeper`, then check `ls`.

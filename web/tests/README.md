# Web tests: what runs where, and why

| level | where | run | time (14-core Mac, loaded) |
|---|---|---|---|
| unit / component | `**/*.test.ts` (vitest; a few drive a headless Chromium) | `pnpm test` | ~6 s |
| e2e, fast (the gate) | `e2e/*.spec.ts` against a real `miref-host` + `iroh-relay` | `bash scripts/test_web_e2e.sh` | ~3–4 min |
| everything | fast e2e, then `@perf` e2e on one worker, then harness suites (`text input media ui platform overlay canvas`) | `FULL=1 bash scripts/test_web_e2e.sh` | see the script's summary |

On GitHub (public repository, "Test" workflow) all of this runs on every push to main, together with the Rust and
desktop tests; `gh workflow run test.yml -f only=browser` (or `core`, `desktop`, `web`) runs one group. Prefer it to
running the whole suite on your own machine.

Rules for every test here:

- **One test per behaviour, at the cheapest level that catches it.** A rule the core decides is a Rust test; a
  browser mapping is a harness test; a whole flow through host, relay and page is e2e.
- **No blind waits.** Wait on a condition: a locator assertion, `expect.poll`, `waitForFunction`, a host line, or the
  e2e helpers in `e2e/harness.ts`: `waitTicks` (n core ticks happened: "still unsent after a tick"), `settled` (a
  value unchanged across at least 5 animation frames, counted from before the read: a zoom at rest), `frames` (two animation frames: layout and panels follow the last input).
  A negative check ("nothing reached the host") is two-sided: after a tick nothing is unsent or uploading on the page
  (`expectNoEdit`) AND the host's items or doc-hash are unchanged, since an edit that was made is either still unsent
  or already confirmed by the host. The timed waits left are named in a comment: gesture
  timing (a tap, a 700 ms long press, the 500 ms hold timer under test), the idle-second contract, the text raster
  debounce.
- **Ports and workers per run.** Every config picks free ports (`ports.ts`) and never reuses another worktree's dev
  server; two runs on one machine do not meet. e2e uses 60 % of the cores (each test drives a browser, a host and a
  relay), the harness suites every core but two. `@perf` tests (frame rate, main-thread blocking, per-update cost)
  run alone after the rest on one worker (harness: `MIREF_PW_PERF=1`; e2e: `MIREF_E2E_PERF=1`; both under `FULL=1`).
- **Screenshots only as baselines.** Layout is checked by geometry (inside the viewport, no overlap, 44 px targets,
  board share) at every size; a few canonical states are `toHaveScreenshot` baselines with a tolerance.
  `MIREF_PHONE_SHOTS=<dir>` saves a PNG per phone state for a human; it asserts nothing.

## e2e device matrix

Every e2e test runs on `chromium`. Device projects run only the tests tagged for them (`e2e/playwright.config.ts`):
`@device` = all four, `@webkit`, `@iphone`, `@ipad`, `@pixel`, `@no-chromium`. There is no five-project matrix mode:
device-only tests have no in-body skips (the old `MIREF_E2E_MATRIX=1` is gone).

| spec › test | projects | why there |
|---|---|---|
| viewer › a view link shows the items, text and images, same-origin and relay traffic | all 5 | first load per engine and device (wasm, CSP, fonts, text and image decode); feeds the first-load report |
| viewer › a move on the host is visible within 2 s | chromium | sync logic + budget, engine-independent |
| viewer › an approval link waits, then opens after approve | chromium | access logic (core) |
| viewer › a revoked link / a wrong secret shows the core message | chromium | access logic (core) |
| viewer › remove-guest closes the view | chromium | access logic (core) |
| viewer › after a relay restart the viewer is live again within 15 s | chromium | transport logic |
| viewer › reload paints the cached board before the peer answers | chromium, webkit, iPhone 15 | IndexedDB and Blob storage differ on the Safari engines |
| viewer › two viewers at once | chromium | sync logic |
| viewer › pinch and double tap zoom on touch devices | iPhone 15, Pixel 7 | touch gestures: WebKit synthetic touch and Chromium CDP touch (iPad = iPhone's WebKit path) |
| viewer › slideshow next and previous | chromium | core shortcut and panels |
| viewer › canvas debug panel only with ?debug=canvas, Copy gives JSON | chromium | diagnostics, engine-independent |
| edit › a dragged item reaches the host within 2 s, same-origin and relay traffic | all 5 | the core edit path with every pointer kind (mouse, WebKit touch, Chromium touch) |
| edit › resize and rotate by handle | chromium, iPhone 15 | fine pointer vs coarse pointer (bigger handles, explicit rotate handle) |
| edit › delete and undo | chromium, webkit | Ctrl+Z vs Meta+Z (Mac user agent) |
| edit › a note is added and typed, the host has the text | all 5 | text input / IME differs per engine and keyboard |
| edit › drop, paste and the picker add images | chromium, webkit, iPhone 15 | DataTransfer, ClipboardEvent, file chooser on the Safari engines; the phone style bar's Done |
| edit › five photos dropped at once: long tasks | chromium, Pixel 7, `@perf` (FULL=1) | a measurement; longtask entries exist on Chromium only |
| edit › a host move during a web drag: both end equal | chromium | convergence logic |
| edit › set-guest-role view: the dock goes and a drag changes nothing | chromium | role logic |
| edit › relay down / long outage, edit, relay back within 15 s | chromium | offline queue and reconnect logic (two paths: before and after the page notices) |
| edit › demoted / removed while offline with an unsent edit | chromium | role + offline logic |
| edit › a view link is still read-only | chromium | role logic |
| edit › a HEIC file is refused (Chromium) | chromium | WebKit decodes HEIC itself |
| edit › a file over the browser limit is refused | chromium, iPhone 15, Pixel 7 | 64 MB desktop vs 32 MB phone limit (phone detection per device) |
| edit › touch: pan, hold then drag moves, a second finger cancels | iPhone 15, Pixel 7 | touch gestures on both engines |
| edit › phone text editing hides chrome, keeps the caret above the keyboard | iPhone 15, Pixel 7 | phone layout + soft keyboard |
| phone-layout › phone chrome states | iPhone 15, Pixel 7 | the whole phone flow on the real device projects (WebKit; Android UA) |
| phone-layout › phone chrome states at 390x844 | chromium (touch emulation) | the same flow on Chromium touch emulation |
| phone-layout › three baseline screenshots + geometry at 360x780 (390x844: the flow checks every state) | chromium (touch emulation) | portrait, portrait with the page sheet, on its side: `toHaveScreenshot`; geometry of every state |
| phone-layout › geometry at 375x667, 430x932 | chromium (touch emulation) | every state, SE-class and large phones |
| phone-layout › geometry on its side at 844x390, 932x430 | chromium (touch emulation) | every state, landscape |

## Removed or merged → what still covers it

| removed / merged | covered by |
|---|---|
| 4 device runs of every logic test (sync, access, roles, offline, slideshow, debug panel, HEIC, view-only) | the chromium run of the same test; the logic is the core's, the engine does not change it |
| viewer › image blobs arrive and are drawn | merged into viewer › a view link shows the items, text and images (same page load) |
| viewer › dragging an item in the viewer changes nothing on the host | edit › a view link is still read-only (now also the Shift+Arrow nudge and "no docUpdate from the guest") |
| edit › an editor link shows the dock | every edit test opens an editor link and asserts the dock first |
| iPad and webkit runs of touch / phone tests (skipped in the body before, after the fixtures had started a host) | not scheduled at all now (tags) |
| phone-layout › full flow at 360x780, 430x932, 844x390 on chromium | the flow once at 390x844 + iPhone 15 + Pixel 7; geometry of every state at six sizes (three tests) |
| up to 42 PNGs per phone-layout run (6 sizes × 7 states) | geometry checks at every size + 3 `toHaveScreenshot` baselines; `MIREF_PHONE_SHOTS` stays opt-in |
| tests/canvas › canvas debug panel appears only with ?debug=canvas (harness, 5 projects) | e2e viewer › canvas debug panel … (real app; now also pointer-events and card position); counters in `canvas/diagnostics.test.ts` |
| tests/app smoke (W11: one guest link opens on chromium + webkit; `run_smoke.sh`) | e2e viewer › a view link shows the items, text and images (all 5 projects, same traffic and CSP checks) |
| tests/canvas › chromium GPU project in every run | opt-in: `MIREF_CANVAS_GPU=1` |
| tests/canvas › fixture frame renders like the approved screenshot | the first half of "… and again after a lost WebGL context" (same load, same baseline) |
| tests/canvas › 30 fps pan on chromium, webkit, iPad, Pixel (logged only, never asserted) | the iPhone 15 run, the one with the budget |

## Known open issue (22/11)

`edit › drop, paste and the picker add images` can fail under heavy CPU load (many parallel workers on a busy
machine): the host has the new item but never the blob. Seen two ways: the hash stays in the page's
`pending().uploads` (never sent), or the page has confirmed it while the host's `blob` says `have: false`. With one
worker it always passes in ~10 s. This is a product sync issue, not a test wait; the failure message prints the
page's pending uploads and the host's stderr.

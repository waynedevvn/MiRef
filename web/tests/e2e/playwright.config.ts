// W12 end-to-end suite. Run it through scripts/test_web_e2e.sh, which builds the debug wasm (dev-links), miref-host
// and the e2e vite build, and sets MIREF_E2E_DIST, MIREF_HOST_BIN and IROH_RELAY.
//
// Device matrix only where the device matters. Every test runs on `chromium`. A test runs on a device project only
// when it carries that project's tag (or `@device`, which means all four):
//   @webkit  Desktop Safari        @iphone  iPhone 15 (WebKit, touch, phone)
//   @ipad    iPad (gen 7)          @pixel   Pixel 7 (Chromium, touch, phone, Android UA)
//   @device  all four of the above
//   @no-chromium  not on chromium (touch- or phone-only tests; chromium has neither)
//   @perf    measurements and performance budgets. MIREF_E2E_PERF=1 runs ONLY the `@perf` tests (still per their
//            device tags), on one worker so nothing else steals their CPU; without it they never run. The script's
//            FULL=1 runs the fast suite, then a MIREF_E2E_PERF=1 pass.
// (The old MIREF_E2E_MATRIX=1 "every test on every project" mode is gone: device-only tests carry no in-body skips.)
import { defineConfig, devices } from '@playwright/test';
import { availableParallelism } from 'node:os';
import { portFromEnv, workers } from '../ports';

// Each e2e test drives a browser, a miref-host and (per worker) a relay: about 1.5 busy cores, so 60 % of the cores
// (9 on 14). More workers were not faster on a loaded 14-core Mac, only flakier (CPU-starved uploads and reconnects).
const W = workers(process.env.MIREF_E2E_WORKERS, Math.ceil(availableParallelism() * 0.6));
// A free page port and W consecutive relay ports (one relay per worker), picked once per run unless set.
const port = portFromEnv('MIREF_E2E_PORT');
portFromEnv('MIREF_E2E_RELAY_PORT', W);
const baseURL = `http://127.0.0.1:${port}`;
const dist = process.env.MIREF_E2E_DIST ?? 'dist-e2e';
// A fulfilled (CSP-injected) page has no address space, so Chromium's Local Network Access check would block the
// loopback dev relay; in production page and relay are both public.
const chromeArgs = { launchOptions: { args: ['--disable-features=LocalNetworkAccessChecks'] } };

const perf = process.env.MIREF_E2E_PERF === '1';
// Playwright matches `grep` against the title with its tags: a device project takes its own tag (or @device), and
// in a perf pass only those that are also @perf.
const only = (tag: string) => new RegExp(`${perf ? '^(?=.*@perf\\b)' : ''}(?=.*(@device|@${tag})\\b)`);
const noPerf = perf ? undefined : /@perf\b/;
const chromium = perf ? { grep: /@perf\b/, grepInvert: /@no-chromium\b/ } : { grepInvert: /@no-chromium\b|@perf\b/ };

export default defineConfig({
  testDir: '.',
  testMatch: '*.spec.ts',
  outputDir: process.env.MIREF_E2E_OUT ?? 'test-results/e2e',
  use: { baseURL, headless: true, trace: 'off', video: 'off', screenshot: 'off',
    // MIREF_E2E_WS: drive a browser on another machine (Playwright launchServer endpoint).
    ...(process.env.MIREF_E2E_WS ? { connectOptions: { wsEndpoint: process.env.MIREF_E2E_WS } } : {}) },
  // Phone layout baselines (phone-layout.spec.ts): chrome only, the board canvas is hidden.
  expect: { timeout: 15000, toHaveScreenshot: { maxDiffPixelRatio: 0.01, threshold: 0.2, animations: 'disabled' } },
  snapshotPathTemplate: '{testDir}/{testFileName}-snapshots/{arg}-{projectName}{ext}',
  projects: [
    { name: 'chromium', ...chromium, use: { ...devices['Desktop Chrome'], ...chromeArgs } },
    { name: 'webkit', grep: only('webkit'), grepInvert: noPerf, use: { ...devices['Desktop Safari'] } },
    { name: 'iPhone 15', grep: only('iphone'), grepInvert: noPerf, use: { ...devices['iPhone 15'] } },
    { name: 'iPad (gen 7)', grep: only('ipad'), grepInvert: noPerf, use: { ...devices['iPad (gen 7)'] } },
    { name: 'Pixel 7', grep: only('pixel'), grepInvert: noPerf, use: { ...devices['Pixel 7'], ...chromeArgs } },
  ],
  webServer: {
    command: `pnpm exec vite preview --config tests/e2e/vite.config.ts --outDir "${dist}" --host 127.0.0.1 --port ${port} --strictPort`,
    url: baseURL,
    reuseExistingServer: false,
    cwd: '../..',
  },
  reporter: [['list'], ['json', { outputFile: process.env.MIREF_E2E_JSON ?? 'test-results/e2e/report.json' }]],
  // GitHub's machines have few cores and no GPU: the same steps take about twice as long there.
  timeout: process.env.CI ? 300000 : 120000,
  // One relay per worker (MIREF_E2E_RELAY_PORT + worker index); hosts are per test.
  workers: perf ? 1 : W,
  fullyParallel: true,
  retries: 0,
});

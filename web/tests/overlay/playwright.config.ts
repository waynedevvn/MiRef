import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own free port and CPU workers (../ports.ts): the screenshot fixtures are independent pages, so they run in
// parallel. `@perf` (60 updates under 4 ms each) runs only with MIREF_PW_PERF=1, alone.
const h = harness({ url: '/tests/overlay/harness.html' });

export default defineConfig({
  ...h,
  testDir: '.',
  testMatch: '*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  expect: { toHaveScreenshot: { maxDiffPixelRatio: 0.02, threshold: 0.2 } },
  snapshotPathTemplate: '{testDir}/{testFileName}-snapshots/{arg}-{projectName}{ext}',
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    { name: 'webkit', use: { ...devices['Desktop Safari'] } },
    { name: 'iPhone 15', use: { ...devices['iPhone 15'] } },
    { name: 'iPad (gen 7)', use: { ...devices['iPad (gen 7)'] } },
    { name: 'Pixel 7', use: { ...devices['Pixel 7'] } },
  ],
  timeout: 60000,
});

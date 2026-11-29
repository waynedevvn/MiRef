import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own free port and CPU workers (../ports.ts). `@perf` (the 30 fps pan) runs only with MIREF_PW_PERF=1, alone.
const h = harness({ url: '/tests/canvas/harness.html' });

export default defineConfig({
  ...h,
  // GPU / software-GL timing tests (context loss, texture budget, GIF frames) fail when they share the machine:
  // parallel workers made 4 of them time out (22/11), while one worker passes. Keep this suite serial.
  workers: 1,
  testDir: '.',
  testMatch: '*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  // One approved screenshot per project (canvas.spec.ts-snapshots/), compared with a tolerance.
  expect: { toHaveScreenshot: { maxDiffPixelRatio: 0.02, threshold: 0.2 } },
  snapshotPathTemplate: '{testDir}/{testFileName}-snapshots/{arg}-{projectName}{ext}',
  // The `@perf` pan (30 fps budget) is an iPhone 15 acceptance: the other projects never run it.
  projects: [
    { name: 'chromium', grepInvert: /@perf\b/, use: { ...devices['Desktop Chrome'] } },
    { name: 'webkit', grepInvert: /@perf\b/, use: { ...devices['Desktop Safari'] } },
    { name: 'iPhone 15', use: { ...devices['iPhone 15'] } },
    { name: 'iPad (gen 7)', grepInvert: /@perf\b/, use: { ...devices['iPad (gen 7)'] } },
    { name: 'Pixel 7', grepInvert: /@perf\b/, use: { ...devices['Pixel 7'] } },
    // Headless Chromium draws with SwiftShader (software GL) unless told to use the GPU (S0 note). Not one of the
    // five acceptance projects: MIREF_CANVAS_GPU=1 adds it (then --project="chromium GPU" for GPU numbers only).
    ...(process.env.MIREF_CANVAS_GPU === '1' ? [{
      name: 'chromium GPU',
      use: { ...devices['Desktop Chrome'], launchOptions: { args: ['--use-angle=metal', '--enable-gpu', '--ignore-gpu-blocklist'] } },
    }] : []),
  ],
  timeout: 90000,
});

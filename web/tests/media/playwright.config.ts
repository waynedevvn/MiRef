import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own free port and CPU workers (../ports.ts). `@perf` (main thread never blocked over 50 ms) runs only with
// MIREF_PW_PERF=1, alone.
const h = harness({ url: '/tests/media/harness.html' });

export default defineConfig({
  ...h,
  testDir: '.',
  testMatch: '*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    { name: 'webkit', use: { ...devices['Desktop Safari'] } },
  ],
  timeout: 45000,
});

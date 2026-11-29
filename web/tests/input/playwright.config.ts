import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own free port and CPU workers (../ports.ts). `@perf` (the 1 s idle contract) runs only with MIREF_PW_PERF=1, alone.
const h = harness({ url: '/tests/input/harness.html' });

export default defineConfig({
  ...h,
  testDir: '.',
  testMatch: '*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    { name: 'webkit', use: { ...devices['Desktop Safari'] } },
    { name: 'iPhone 15', use: { ...devices['iPhone 15'] } },
  ],
  timeout: 45000,
});

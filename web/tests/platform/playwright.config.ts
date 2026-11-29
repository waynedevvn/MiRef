import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own config so this folder stays self-contained: `pnpm exec playwright test -c tests/platform`. Own free port and
// CPU workers (../ports.ts); every test has its own browser context, so its own IndexedDB.
const h = harness();

export default defineConfig({
  ...h,
  testDir: '.',
  testMatch: '*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  projects: [
    { name: 'webkit', use: { ...devices['Desktop Safari'] } },
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
  ],
  timeout: 45000,
});

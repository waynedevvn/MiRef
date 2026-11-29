import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own free port (another worktree's dev server on 1430 must never be reused) and CPU workers (../ports.ts).
const h = harness({ url: '/tests/text/harness.html' });

export default defineConfig({
  ...h,
  testDir: '.',
  testMatch: '*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    { name: 'webkit', use: { ...devices['Desktop Safari'] } },
    { name: 'iPhone 15', use: { ...devices['iPhone 15'] } },
    { name: 'iPad (gen 7)', use: { ...devices['iPad (gen 7)'] } },
    { name: 'Pixel 7', use: { ...devices['Pixel 7'] } },
  ],
  timeout: 30000,
});

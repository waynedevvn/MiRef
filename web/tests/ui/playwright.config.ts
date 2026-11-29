import { defineConfig, devices } from '@playwright/test';
import { harness } from '../ports';

// Own free port and CPU workers (../ports.ts).
const h = harness({ url: '/tests/ui/harness.html' });

export default defineConfig({
  ...h,
  testDir: '.',
  testMatch: '**/*.spec.ts',
  use: { baseURL: h.baseURL, headless: true },
  projects: [
    { name: 'iPhone 15', use: { ...devices['iPhone 15'] } },
    { name: 'Pixel 7', use: { ...devices['Pixel 7'] } },
    { name: 'iPad (gen 7)', use: { ...devices['iPad (gen 7)'] } },
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
  ],
  timeout: 45000,
});

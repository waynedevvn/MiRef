// `pnpm test:e2e`: the e2e suite (tests/e2e/playwright.config.ts) from the web folder. It needs the binaries and the
// build that scripts/test_web_e2e.sh prepares (MIREF_E2E_DIST, MIREF_HOST_BIN, IROH_RELAY); without them every test
// skips. Prefer the script.
import { defineConfig } from '@playwright/test';
import e2e from './tests/e2e/playwright.config';

export default defineConfig({
  ...e2e,
  testDir: 'tests/e2e',
  snapshotPathTemplate: 'tests/e2e/{testFileName}-snapshots/{arg}-{projectName}{ext}',
  webServer: { ...(e2e.webServer as object), cwd: '.' } as typeof e2e.webServer,
});

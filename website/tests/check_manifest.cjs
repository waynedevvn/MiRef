// Run with PLAYWRIGHT_MODULE pointing to an installed Playwright package.
const assert = require('node:assert/strict');
const path = require('node:path');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

const website = path.resolve(__dirname, '..');
const manifest = {
  version: '0.1.0', published_at: '2026-11-17T00:00:00Z',
  url: 'https://example.test/releases/miref.zip', size: 18224588,
  sha256: 'a'.repeat(64), changelog_url: 'https://example.test/changelog.md',
};

(async () => {
  const browser = await chromium.launch({ headless: true });
  try {
    for (const scenario of [
      { name: 'valid manifest', value: manifest },
      { name: 'manifest HTTP failure', value: manifest, status: 503, unavailable: true },
      { name: 'missing version', value: { ...manifest, version: undefined }, unavailable: true },
      { name: 'invalid size', value: { ...manifest, size: null }, unavailable: true },
      { name: 'unsafe download', value: { ...manifest, url: 'javascript:alert(1)' }, unavailable: true },
      { name: 'unsafe changelog', value: { ...manifest, changelog_url: 'http://example.test/notes' }, unavailable: true },
      { name: 'windows installer', value: { ...manifest, installer_url: 'https://example.test/releases/miref-setup.exe' }, href: 'https://example.test/releases/miref-setup.exe' },
      { name: 'unsafe installer', value: { ...manifest, installer_url: 'javascript:alert(1)' } },
    ]) {
      const page = await browser.newPage();
      await page.route('https://example.test/**', async (route) => {
        const pathname = new URL(route.request().url()).pathname;
        if (pathname === '/beta.json') {
          await route.fulfill({ status: 404, body: '' });
        } else if (pathname === '/update.json') {
          await route.fulfill({ status: scenario.status || 200, json: scenario.value });
        } else if (pathname === '/update-macos.json') {
          await route.fulfill({ json: { ...manifest, platform: 'macos-universal', build: 4, url: 'https://example.test/releases/MiRef-build4.dmg' } });
        } else if (pathname === '/changelog.md') {
          await route.fulfill({ status: scenario.changelogStatus || 200, contentType: 'text/plain', body: '# Release notes\n- <script>alert(1)</script>\n- Offline boards' });
        } else {
          const file = path.join(website, pathname === '/' ? 'index.html' : pathname);
          await route.fulfill({ path: file });
        }
      });
      await page.goto('https://example.test/', { waitUntil: 'networkidle' });
      assert.equal(await page.locator('.release-panel').count(), 0, scenario.name);
      assert.equal(await page.locator('#macos-download').getAttribute('href'), 'https://example.test/releases/MiRef-build4.dmg', scenario.name);
      assert.equal(await page.locator('[data-download="macos"]').getAttribute('href'), 'https://example.test/releases/MiRef-build4.dmg', scenario.name);
      if (scenario.unavailable) {
        assert.equal(await page.locator('#hero-version').textContent(), 'release unavailable', scenario.name);
        assert.equal(await page.locator('#windows-download').getAttribute('href'), 'https://dl.e18.us/miref/releases/MiRef-0.2.0-beta.23-windows-x86_64.zip', scenario.name);
        assert.match(await page.locator('#changelog-list').textContent(), /could not be checked/i, scenario.name);
      } else {
        assert.equal(await page.locator('#hero-version').textContent(), 'v0.1.0');
        const href = scenario.href || manifest.url;
        assert.equal(await page.locator('#windows-download').getAttribute('href'), href, scenario.name);
        assert.equal(await page.locator('[data-download="windows"]').getAttribute('href'), href, scenario.name);
        assert.match(await page.locator('#changelog-list').textContent(), /^Version 0\.1\.0, published /);
        assert.equal(await page.locator('script', { hasText: 'alert(1)' }).count(), 0);
      }
      console.log(`PASS: ${scenario.name}`);
      await page.close();
    }
  } finally {
    await browser.close();
  }
})().catch((error) => { console.error(error); process.exitCode = 1; });

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test, type Page } from '@playwright/test';

const here = path.dirname(fileURLToPath(import.meta.url));
const summaryPath = path.resolve(here, '../fixtures/overlay/summary.json');

interface FixtureSummary {
  file: string;
  name: string;
  cursor: string;
  parts: number;
  rects: number;
  lines: number;
  labels: number;
  cursors: number;
  carets: number;
}

const FIXTURES: FixtureSummary[] = JSON.parse(fs.readFileSync(summaryPath, 'utf8'));
const URL = '/tests/overlay/harness.html';

async function open(page: Page) {
  page.on('console', (m) => {
    if (m.type() === 'error') console.log(`[overlay-page] ${m.text()}`);
  });
  await page.goto(URL);
  await page.waitForFunction(() => Boolean(window.__overlay));
}

for (const fx of FIXTURES) {
  test(`fixture "${fx.name}" matches approved screenshot`, async ({ page }) => {
    await open(page);
    const applied = await page.evaluate((name) => window.__overlay!.loadFixture(name), fx.name);
    expect(applied).not.toBeNull();
    expect(applied!.parts.length).toBe(fx.parts);
    await expect(page).toHaveScreenshot(`${fx.name}.png`, { animations: 'disabled' });
  });
}

test('60 updates of a 64-ghost list stay under 4 ms each', { tag: '@perf' }, async ({ page }, info) => {
  await open(page);
  const res = await page.evaluate(() => window.__overlay!.benchGhosts(60, 64));
  const line = `${info.project.name}: 60x64 ghosts — avg ${res.avgMs.toFixed(2)} ms, p95 ${res.p95Ms.toFixed(2)} ms, max ${res.maxMs.toFixed(2)} ms, reusedAll=${res.reusedAll}`;
  console.log(line);
  info.annotations.push({ type: 'perf', description: line });

  expect(res.frames).toBe(60);
  expect(res.ghosts).toBe(64);
  expect(res.reusedAll).toBe(true);
  for (let i = 0; i < res.samples.length; i++) {
    expect(
      res.samples[i],
      `${info.project.name} frame ${i + 1} took ${res.samples[i].toFixed(2)} ms (budget < 4 ms)`,
    ).toBeLessThan(4);
  }
});

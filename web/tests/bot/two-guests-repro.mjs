// Minimal repro: two web guests on one edit host. One edit at a time, then: is anything unsent, does the other page
// have it (after Fit all), does the owner have it.
import { chromium } from '@playwright/test';
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const env = process.env;
const PORT = Number(env.PORT ?? 33604);
const BASE = `http://127.0.0.1:${PORT}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const server = spawn('pnpm', ['exec', 'vite', 'preview', '--config', 'tests/e2e/vite.config.ts', '--outDir', env.PAGE_DIST, '--host', '127.0.0.1', '--port', String(PORT), '--strictPort'], { stdio: 'ignore' });
const lines = [];
const host = spawn(env.HOST_BIN, ['--data', mkdtempSync(join(tmpdir(), 'repro-')), '--relay', env.RELAY, '--role', 'edit'], { stdio: 'pipe', env: { ...env, RUST_LOG: env.RUST_LOG ?? 'warn' } });
let buf = '';
host.stdout.on('data', (c) => { buf += c; let i; while ((i = buf.indexOf('\n')) >= 0) { const l = buf.slice(0, i); buf = buf.slice(i + 1); try { lines.push(JSON.parse(l)); } catch {} } });
host.stderr.on('data', (c) => process.stderr.write(`[host] ${c}`));
const waitFor = async (pred, ms = 30000, from = 0) => { const end = Date.now() + ms; while (Date.now() < end) { const f = lines.slice(from).find(pred); if (f) return f; await sleep(50); } throw new Error('timeout'); };
const state = async () => { const from = lines.length; host.stdin.write('state\n'); return waitFor((l) => l.type === 'state', 20000, from); };

const read = (page) => page.evaluate(() => {
  const v = window.__miref.viewer;
  const imgs = [], texts = [];
  for (const n of v.player.scene.nodes.values()) {
    const c = n.content; if (!c) continue;
    if (c.op === 4 && c.source) imgs.push(c.source.slice(0, 8));
    if (c.op === 5 && c.runs) texts.push(c.runs.map((r) => r.text).join(''));
  }
  return { state: v.root.getAttribute('data-state'), pending: v.app.pending(), imgs: imgs.sort(), texts };
});

async function open(browser, name) {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 800 } })).newPage();
  page.on('console', (m) => { if (/warn|error/.test(m.type())) console.log(`[${name} ${m.type()}] ${m.text().slice(0, 300)}`); });
  page.on('pageerror', (e) => console.log(`[${name} pageerror] ${e}`));
  const link = lines.find((l) => l.type === 'link').url;
  await page.goto(`${BASE}/b/${link.slice(link.indexOf('/b/') + 3)}`);
  await page.locator('.miref-viewer[data-state="live"][data-painted="true"]').waitFor({ timeout: 60000 });
  return page;
}

async function report(step, A, B) {
  for (let k = 0; k < 20; k++) {
    const [a, b] = [await read(A), await read(B)];
    if (!a.pending.unsent && !b.pending.unsent) break;
    await sleep(500);
  }
  await A.keyboard.press('Home'); await B.keyboard.press('Home'); await sleep(1500);
  const [a, b, h] = [await read(A), await read(B), await state()];
  const himgs = h.items.filter((i) => i.asset).map((i) => i.asset.slice(0, 8)).sort();
  console.log(`\n== ${step}`);
  console.log(`owner: ${h.items.length} items, imgs ${himgs.length}, guests ${h.guests.length}, peers ${h.peers.length}`);
  for (const [n, s] of [['A', a], ['B', b]]) {
    const miss = himgs.filter((x) => !s.imgs.includes(x)), extra = s.imgs.filter((x) => !himgs.includes(x));
    console.log(`${n}: ${s.state} unsent=${s.pending.unsent} uploads=${s.pending.uploads.length} imgs ${s.imgs.length} missing [${miss}] extra [${extra}] texts ${s.texts.length}`);
  }
}

async function addNote(page, text) {
  await page.keyboard.press('Escape');
  await page.locator('[data-panel="dock"] [data-node-id="dock:note"]').first().click();
  await page.mouse.click(500 + Math.random() * 300, 300 + Math.random() * 200);
  await page.locator('textarea, [contenteditable="true"]').first().waitFor({ state: 'attached' });
  await page.keyboard.type(text);
  await page.keyboard.press('Escape');
}

(async () => {
  await waitFor((l) => l.type === 'link');
  const browser = await chromium.launch({ args: ['--disable-features=LocalNetworkAccessChecks'] });
  const A = await open(browser, 'A');
  const B = await open(browser, 'B');
  await sleep(3000);
  await report('both open', A, B);
  await addNote(A, 'note from A');
  await report('A added a note', A, B);
  await addNote(B, 'note from B');
  await report('B added a note', A, B);
  // Move an image on A.
  await A.keyboard.press('Home'); await sleep(1000);
  const p = await A.evaluate(() => { const v = window.__miref.viewer; const r = v.root.querySelector('.miref-canvas').getBoundingClientRect();
    for (const n of v.player.scene.nodes.values()) { const c = n.content; if (c?.op === 4) { const w = n.world; return { x: r.left + w[0] * c.width / 2 + w[4], y: r.top + w[3] * c.height / 2 + w[5] }; } } });
  await A.mouse.click(p.x, p.y); await A.mouse.move(p.x, p.y); await A.mouse.down();
  for (let i = 1; i <= 10; i++) { await A.mouse.move(p.x + i * 8, p.y + i * 5); await sleep(16); }
  await A.mouse.up();
  await report('A moved an image', A, B);
  await A.keyboard.press('Escape'); await B.keyboard.press('Escape');
  await report('after escape', A, B);
  await browser.close(); host.stdin.write('quit\n'); server.kill(); setTimeout(() => process.exit(0), 1500);
})().catch((e) => { console.error(e); process.exit(1); });

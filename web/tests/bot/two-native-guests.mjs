// Same repro with native guests: owner + two `miref-host --join` guests. Guest 1 adds a note; does guest 2 get it?
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const env = process.env;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function proc(name, args) {
  const p = { name, lines: [], buf: '' };
  p.child = spawn(env.HOST_BIN, ['--data', mkdtempSync(join(tmpdir(), `n-${name}-`)), '--relay', env.RELAY, ...args], { stdio: 'pipe', env: { ...env, RUST_LOG: 'warn' } });
  p.child.stdout.on('data', (c) => { p.buf += c; let i; while ((i = p.buf.indexOf('\n')) >= 0) { const l = p.buf.slice(0, i); p.buf = p.buf.slice(i + 1); try { p.lines.push(JSON.parse(l)); } catch {} } });
  p.child.stderr.on('data', () => {});
  p.waitFor = async (pred, ms = 30000, from = 0) => { const end = Date.now() + ms; while (Date.now() < end) { const f = p.lines.slice(from).find(pred); if (f) return f; await sleep(50); } throw new Error(`${name} timeout`); };
  p.cmd = async (line) => { const w = line.split(' ')[0]; const from = p.lines.length; p.child.stdin.write(line + '\n'); return p.waitFor((l) => (w === 'state' ? l.type === 'state' : l.type === 'reply' && l.cmd === w), 20000, from); };
  return p;
}
const texts = async (p) => (await p.cmd('state')).items.map((i) => i.text).filter(Boolean);
(async () => {
  const owner = proc('owner', ['--role', 'edit', '--name', 'Owner']);
  const link = (await owner.waitFor((l) => l.type === 'link')).url;
  const g1 = proc('g1', ['--join', link, '--name', 'Guest 1']);
  const g2 = proc('g2', ['--join', link, '--name', 'Guest 2']);
  for (const g of [g1, g2]) await g.waitFor((l) => l.type === 'state' || l.type === 'ready', 60000).catch(() => {});
  for (let k = 0; k < 60; k++) { const [a, b] = [await g1.cmd('state'), await g2.cmd('state')]; if (a.hasBoard && b.hasBoard && !a.readOnly && !b.readOnly) break; await sleep(500); }
  console.log('owner', (await owner.cmd('state')).items.length, 'g1', (await g1.cmd('state')).items.length, 'g2', (await g2.cmd('state')).items.length);
  console.log('g1 note:', JSON.stringify(await g1.cmd('note native note from guest 1')).slice(0, 120));
  for (let k = 0; k < 20; k++) {
    const [o, a, b] = [await texts(owner), await texts(g1), await texts(g2)];
    const has = (t) => t.includes('native note from guest 1');
    if (k === 19 || (has(o) && has(b))) { console.log(`after ${k * 0.5}s: owner ${has(o)} g1 ${has(a)} g2 ${has(b)}`); break; }
    await sleep(500);
  }
  console.log('g2 note:', JSON.stringify(await g2.cmd('note native note from guest 2')).slice(0, 120));
  for (let k = 0; k < 20; k++) {
    const [o, a] = [await texts(owner), await texts(g1)];
    const has = (t) => t.includes('native note from guest 2');
    if (k === 19 || (has(o) && has(a))) { console.log(`after ${k * 0.5}s: owner ${has(o)} g1 ${has(a)}`); break; }
    await sleep(500);
  }
  const hashes = await Promise.all([owner, g1, g2].map(async (p) => (await p.cmd('doc-hash')).hash));
  console.log('doc hashes equal:', new Set(hashes).size === 1, hashes.map((h) => String(h).slice(0, 10)));
  for (const p of [owner, g1, g2]) p.child.stdin.write('quit\n');
  setTimeout(() => process.exit(0), 2000);
})().catch((e) => { console.error(e); process.exit(1); });

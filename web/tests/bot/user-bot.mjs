// User bot: two people edit one shared board at the same time, through the real UI, on two machines.
//
//   host   miref-host --role edit (the board owner). HOST_BIN may be a wrapper that runs it on another machine.
//   user A a browser on this machine (mouse, desktop size)
//   user B a browser on another machine (BROWSER_WS = a Playwright launchServer endpoint), or a second local one
//   watcher (optional) the desktop app on the other machine, joined as a guest; read from its MIREF_CHECK_DUMP file
//
// Each user loops: think 0.4–2 s, pick an action by weight (add note, type, edit text, move, resize, delete + undo,
// drop an image, pan, zoom, undo/redo), do it with real pointer and keyboard input, and check what a user expects
// (my note reaches the owner and the other person; my image's bytes reach the owner; my move lands). Every CHECK_S
// seconds both users stop, wait until nothing is unsent, and the bot compares owner, A, B (and the desktop watcher):
// same images in the same places, same note texts. Page errors and error toasts are failures too.
//
// Env: HOST_BIN, RELAY (default n0), PAGE_DIST (an e2e dist with dev links), PORT (page server),
//      BROWSER_WS (user B's browser), DURATION_S (default 600), CHECK_S (default 60), SEED, OUT (report folder),
//      DESKTOP_SSH (ssh arguments, e.g. "-o ControlPath=… user@host", to add the desktop watcher), DESKTOP_DIR (on that machine).
import { chromium } from '@playwright/test';
import { spawn, execFileSync } from 'node:child_process';
import { appendFileSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { deflateSync, crc32 } from 'node:zlib';

const env = process.env;
const HOST_BIN = env.HOST_BIN;
const RELAY = env.RELAY ?? 'n0';
const PORT = Number(env.PORT ?? 33602);
const BASE = `http://127.0.0.1:${PORT}`;
const DURATION = Number(env.DURATION_S ?? 600) * 1000;
const CHECK_EVERY = Number(env.CHECK_S ?? 60) * 1000;
const OUT = env.OUT ?? mkdtempSync(join(tmpdir(), 'miref-bot-'));
mkdirSync(OUT, { recursive: true });
let seed = Number(env.SEED ?? Date.now() % 100000);
const SEED0 = seed;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const between = (lo, hi) => lo + rnd() * (hi - lo);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
const stamp = () => `${((Date.now() - t0) / 1000).toFixed(1).padStart(6)}s`;
const log = (...a) => console.log(stamp(), ...a);

// ------------------------------------------------------------------ report
const report = { seed: SEED0, started: new Date().toISOString(), actions: {}, intents: [], checkpoints: [], errors: [], latency: [], open: {}, perf: [], resources: [] };
// Every action's target, on one clock, for tracing a failure back to what both people were doing.
const EVENTS = [];
function ev(type, data) {
  const e = { t: Number(((Date.now() - t0) / 1000).toFixed(1)), type, ...data };
  EVENTS.push(e);
  try { appendFileSync(join(OUT, 'events.jsonl'), JSON.stringify(e) + '\n'); } catch { /* report only */ }
}
const fails = [];
function fail(kind, who, detail) {
  const f = { t: stamp().trim(), kind, who, detail };
  fails.push(f);
  log(`FAIL [${who}] ${kind}: ${detail}`);
  return f;
}
function count(who, action) { report.actions[`${who}:${action}`] = (report.actions[`${who}:${action}`] ?? 0) + 1; }

// ------------------------------------------------------------------ owner (miref-host)
class Owner {
  lines = []; buf = ''; stderr = '';
  constructor(args) {
    this.proc = spawn(HOST_BIN, args, { stdio: 'pipe', env: { ...env, RUST_LOG: 'warn' } });
    this.proc.stdout.on('data', (c) => {
      this.buf += c;
      let i;
      while ((i = this.buf.indexOf('\n')) >= 0) {
        const l = this.buf.slice(0, i); this.buf = this.buf.slice(i + 1);
        try { this.lines.push(JSON.parse(l)); } catch { /* not JSON */ }
      }
      if (this.lines.length > 5000) this.lines.splice(0, 4000);
    });
    this.proc.stderr.on('data', (c) => { this.stderr = (this.stderr + c).slice(-4000); });
  }
  async waitFor(pred, ms, what, from = 0) {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      if (this.proc.exitCode !== null) throw new Error(`host exited: ${this.stderr}`);
      const f = this.lines.slice(from).find(pred);
      if (f) return f;
      await sleep(50);
    }
    throw new Error(`host timeout: ${what}`);
  }
  // One command at a time: replies are matched by order.
  queue = Promise.resolve();
  cmd(line) {
    const run = async () => {
      const word = line.split(/\s+/)[0];
      const from = this.lines.length;
      this.proc.stdin.write(line + '\n');
      const r = await this.waitFor((l) => (word === 'state' ? l.type === 'state' : l.type === 'reply' && l.cmd === word), 30000, line, from);
      if (r.ok === false) throw new Error(`${line}: ${r.message}`);
      return r;
    };
    const p = this.queue.then(run, run);
    this.queue = p.catch(() => {});
    return p;
  }
  // Board items on the owner. Callers that ask while a request is out share the next request (sent after they
  // asked), so many trackers never queue up behind each other. `lastAt` estimates when the owner read its board for
  // the newest reply: half way through the ssh round trip, not when the (large) reply arrived here.
  next = null; inflight = Promise.resolve(); lastAt = null;
  items() {
    if (this.next) return this.next;
    this.next = this.inflight.then(() => {
      this.next = null;
      const sent = Date.now();
      const p = this.cmd('state').then((st) => { this.lastAt = sent + (Date.now() - sent) / 2; return st.items; });
      this.inflight = p.catch(() => {});
      return p;
    });
    return this.next;
  }
  quit() { try { this.proc.stdin.write('quit\n'); } catch { /* gone */ } setTimeout(() => this.proc.kill('SIGKILL'), 3000); }
}

// ------------------------------------------------------------------ files
function makePng(w, h) {
  const [r, g, b] = [Math.floor(rnd() * 255), Math.floor(rnd() * 255), Math.floor(rnd() * 255)];
  const rows = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++) {
    rows[y * (w * 3 + 1)] = 0;
    for (let x = 0; x < w; x++) {
      const o = y * (w * 3 + 1) + 1 + x * 3;
      rows[o] = (r + x) & 255; rows[o + 1] = (g + y) & 255; rows[o + 2] = b;
    }
  }
  const chunk = (t, d) => {
    const len = Buffer.alloc(4); len.writeUInt32BE(d.length);
    const td = Buffer.concat([Buffer.from(t), d]);
    const crc = Buffer.alloc(4); crc.writeUInt32BE(crc32(td) >>> 0);
    return Buffer.concat([len, td, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2;
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr), chunk('IDAT', deflateSync(rows)), chunk('IEND', Buffer.alloc(0))]);
}

// ------------------------------------------------------------------ page reads (run in the page)
const READ_SCENE = () => {
  const v = window.__miref?.viewer;
  if (!v) return null;
  const rect = v.root.querySelector('.miref-canvas').getBoundingClientRect();
  const images = [], texts = [];
  for (const n of v.player.scene.nodes.values()) {
    const c = n.content;
    if (!c || !n.shown) continue;
    const w = n.world;
    if (c.op === 4 && c.source) {
      const cx = (c.width ?? 0) / 2, cy = (c.height ?? 0) / 2;
      images.push({ h: c.source, x: w[4], y: w[5], s: Math.hypot(w[0], w[1]), rot: Math.atan2(w[1], w[0]), sw: (c.width ?? 0) * Math.hypot(w[0], w[1]), sh: (c.height ?? 0) * Math.hypot(w[0], w[1]),
        cx: rect.left + w[0] * cx + w[2] * cy + w[4], cy: rect.top + w[1] * cx + w[3] * cy + w[5] });
    } else if (c.op === 5 && c.runs) {
      // A point inside the first line of text (the node's origin is the box corner, where the resize handle sits).
      const s = Math.hypot(w[0], w[1]), r0 = c.runs[0] ?? { x: 0, baseline: 12 };
      texts.push({ text: c.runs.map((r) => r.text).join(''), s, x: rect.left + w[4] + (r0.x + 20) * s, y: rect.top + w[5] + (r0.baseline - 5) * s });
    }
  }
  return { rect: { x: rect.left, y: rect.top, w: rect.width, h: rect.height }, images, texts, pending: v.app.pending() };
};
const scene = (page) => page.evaluate(READ_SCENE);
const squash = (s) => s.replace(/\s+/g, '');

// ------------------------------------------------------------------ a user
class User {
  constructor(name, page, mod, where) { this.name = name; this.page = page; this.mod = mod; this.where = where; this.paused = false; this.busy = false; }
  safe(r) { return { x0: r.x + 70, x1: r.x + r.w - 70, y0: r.y + 110, y1: r.y + r.h - 130 }; }
  inside(p, r) { const s = this.safe(r); return p.x > s.x0 && p.x < s.x1 && p.y > s.y0 && p.y < s.y1; }
  async randomPoint() { const s = this.safe((await scene(this.page)).rect); return { x: between(s.x0, s.x1), y: between(s.y0, s.y1) }; }
  async drag(from, dx, dy, steps = 12) {
    const m = this.page.mouse;
    await m.move(from.x, from.y); await m.down();
    for (let i = 1; i <= steps; i++) { await m.move(from.x + (dx * i) / steps, from.y + (dy * i) / steps); await sleep(16); }
    await m.up();
  }
  async click(p) { await this.page.mouse.click(p.x, p.y, { delay: 40 }); }
  async selectionBox() {
    const box = await this.page.evaluate(() => { const raw = window.__miref.viewer.app.overlay(); return raw ? JSON.parse(raw).selectionBox : null; });
    if (!box) return null;
    const r = (await scene(this.page)).rect;
    return { x: r.x + box[0], y: r.y + box[1], w: box[2], h: box[3] };
  }
  async clickImage(img) {
    await this.click({ x: img.cx, y: img.cy });
    const box = await poll('selection', 2000, () => this.selectionBox());
    // Another item on top took the click: a person would see that and pick again.
    if (!box || Math.abs(box.w - img.sw) > Math.max(10, img.sw * 0.08) || Math.abs(box.h - img.sh) > Math.max(10, img.sh * 0.08)) return null;
    return box;
  }
  async closeEditing() { await this.page.keyboard.press('Escape'); await sleep(80); await this.page.keyboard.press('Escape'); }
  dock(id) { return this.page.locator(`[data-panel="dock"] [data-node-id="dock:${id}"]`).first(); }
}

function phrase() {
  const words = ['moodboard', 'lighting', 'ghost', 'teal', 'rim light', 'Kraken', 'palette', 'thử nghiệm', 'màu sắc', 'ánh sáng',
    'bố cục', 'reference', 'sketch', 'cel-shaded', 'gold', 'ý tưởng', 'chú thích', 'xem lại'];
  const n = 2 + Math.floor(rnd() * 4);
  return `${Array.from({ length: n }, () => pick(words)).join(' ')} #${Math.floor(rnd() * 1e6).toString(36)}`;
}

// ------------------------------------------------------------------ actions
// Who stands for "the owner" in a user's checks: the owner process, or (KEEPER mode, owner stopped) the other page.
const ownerOf = (ctx, u) => (ctx.ownerFor ? ctx.ownerFor(u) : ctx.owner);

async function poll(what, ms, fn) {
  const end = Date.now() + ms; let last;
  while (Date.now() < end) { last = await fn(); if (last) return last; await sleep(250); }
  return null;
}

// Latency: from the end of the user's input (pointer up, Escape) until the owner has it and until the other person's
// page has it (the page scene holds every item, in view or not). Polled every 100 ms on one clock.
async function track(kind, u, ctx, t0, ownerOk, peerOk, ms = 20000) {
  const other = ctx.other(u);
  const res = { kind, who: u.name, where: u.where, ownerMs: null, peerMs: null };
  const end = t0 + ms;
  // The owner's time is when it read its board (see Owner.items), so the ssh trip back does not count.
  const sharedFor = (key) => key === 'ownerMs' && kind !== 'image bytes'; // image bytes ask `blob`, not the board
  const run = async (key, ok) => {
    const shared = sharedFor(key);
    while (Date.now() < end) {
      if (await ok()) {
        const at = shared && ownerOf(ctx, u).lastAt ? Math.min(ownerOf(ctx, u).lastAt, Date.now()) : Date.now();
        res[key] = Math.max(0, Math.round(at - t0));
        return;
      }
      await sleep(shared ? 0 : 50);
    }
  };
  await Promise.all([run('ownerMs', ownerOk), peerOk ? run('peerMs', () => peerOk(other)) : null]);
  report.latency.push(res);
  ev('latency', res);
  return res;
}
// Position of image `h` relative to another image that is unique on the page (camera independent), in board units.
function rel(s, h, ref) {
  const a = s.images.filter((i) => i.h === h), b = s.images.filter((i) => i.h === ref);
  if (a.length !== 1 || b.length !== 1) return null;
  return [(a[0].x - b[0].x) / b[0].s, (a[0].y - b[0].y) / b[0].s];
}
function refFor(s, h) {
  const counts = new Map(); for (const i of s.images) counts.set(i.h, (counts.get(i.h) ?? 0) + 1);
  return s.images.find((i) => i.h !== h && counts.get(i.h) === 1 && Math.abs(i.rot) < 0.01)?.h ?? null;
}

const ACTIONS = {
  // Add a note with the dock's Note tool and type into it (Vietnamese through insertText, like an IME commit).
  async addNote(u, ctx) {
    await u.closeEditing();
    if (!(await u.dock('note').isVisible())) return 'skip';
    await u.dock('note').click();
    const at = await u.randomPoint();
    await u.click(at);
    const sink = u.page.locator('textarea, [contenteditable="true"]').first();
    try { await sink.waitFor({ state: 'attached', timeout: 4000 }); } catch { fail('note-no-text-sink', u.name, 'no text field after placing a note'); return; }
    const text = phrase();
    for (const part of text.split(/(\s+)/)) {
      if (/[^\x00-\x7f]/.test(part)) await u.page.keyboard.insertText(part); else await u.page.keyboard.type(part, { delay: between(20, 70) });
    }
    await u.page.keyboard.press('Escape');
    const t0 = Date.now();
    ctx.notes.add(text);
    ev('target', { who: u.name, action: 'addNote', text });
    const key = squash(text).slice(0, 12);
    const r = await track('note', u, ctx, t0, async () => (await ownerOf(ctx, u).items()).some((i) => i.text && squash(i.text) === squash(text)),
      async (o) => (await scene(o.page)).texts.some((t) => squash(t.text).includes(key)));
    if (r.ownerMs === null) return fail('note-not-on-owner', u.name, `"${text}" not on the owner within 20 s`);
    if (r.peerMs === null) fail('note-not-on-other-user', u.name, `"${text}" not on ${ctx.other(u).name}'s page within 20 s`);
  },
  // Double-click a note's text, add words at the end.
  async editText(u, ctx) {
    await u.closeEditing();
    const s = await scene(u.page);
    const mine = s.texts.filter((t) => t.s > 0.45 && [...ctx.notes].some((n) => squash(t.text).length > 4 && squash(n).startsWith(squash(t.text).slice(0, 8))) && u.inside(t, s.rect));
    if (!mine.length) return 'skip';
    const t = pick(mine);
    await u.page.mouse.dblclick(t.x, t.y, { delay: 30 });
    await sleep(150);
    const editing = await u.page.evaluate(() => { const a = document.activeElement; return !!a && (a.tagName === 'TEXTAREA' || a.getAttribute('contenteditable') === 'true'); });
    if (!editing) { await u.closeEditing(); return 'skip'; }
    await u.page.keyboard.press(u.mod === 'Meta' ? 'Meta+ArrowDown' : 'Control+End');
    const add = ` +${Math.floor(rnd() * 1e5).toString(36)}`;
    await u.page.keyboard.type(add, { delay: 40 });
    await u.page.keyboard.press('Escape');
    const t0 = Date.now();
    ev('target', { who: u.name, action: 'editText', text: t.text.slice(0, 30), add });
    const r = await track('text edit', u, ctx, t0, async () => (await ownerOf(ctx, u).items()).some((i) => i.text && squash(i.text).includes(squash(add))),
      async (o) => (await scene(o.page)).texts.some((x) => x.text.includes(add.trim())));
    if (r.ownerMs === null) return fail('text-edit-not-on-owner', u.name, `"${add.trim()}" not on the owner within 20 s`);
    if (r.peerMs === null) fail('text-edit-not-on-other-user', u.name, `"${add.trim()}" not on the other page within 20 s`);
    for (const n of [...ctx.notes]) if (squash(n).startsWith(squash(t.text).slice(0, 8))) { ctx.notes.delete(n); ctx.notes.add(n + add); }
  },
  // Select an image and drag it.
  async move(u, ctx) {
    await u.closeEditing();
    const s = await scene(u.page);
    // Big enough to grab its middle, not a handle (a person zooms in first).
    const imgs = s.images.filter((i) => u.inside({ x: i.cx, y: i.cy }, s.rect) && Math.min(i.sw, i.sh) >= 48);
    if (!imgs.length) return 'skip';
    const img = pick(imgs);
    const before = (await ownerOf(ctx, u).items()).filter((i) => i.asset === img.h);
    if (Math.abs(img.rot) > 0.01 || !(await u.clickImage(img))) return 'skip';
    const other = ctx.other(u);
    const os = await scene(other.page);
    const ref = refFor(os, img.h);
    const relBefore = ref && rel(os, img.h, ref);
    const ownRef = refFor(s, img.h);
    const ownBefore = ownRef && rel(s, img.h, ownRef);
    const dx = between(-160, 160), dy = between(-120, 120);
    await u.drag({ x: img.cx, y: img.cy }, dx, dy);
    const t0 = Date.now();
    if (before.length !== 1 || Math.hypot(dx, dy) < 30 || !ownBefore) return;
    // Did it move on this page, relative to another image (a drag on a locked item can move the camera instead)?
    const ownAfter = rel(await scene(u.page), img.h, ownRef);
    if (ownAfter && Math.hypot(ownAfter[0] - ownBefore[0], ownAfter[1] - ownBefore[1]) < 1) { ev('target', { who: u.name, action: 'move-locked', h: img.h.slice(0, 8), id: before[0].id }); return 'skip'; }
    ev('target', { who: u.name, action: 'move', h: img.h.slice(0, 8), id: before[0].id, from: [before[0].x, before[0].y], dx: Math.round(dx), dy: Math.round(dy) });
    const r = await track('move', u, ctx, t0, async () => {
      const now = (await ownerOf(ctx, u).items()).find((i) => i.id === before[0].id);
      return !now || Math.hypot(now.x - before[0].x, now.y - before[0].y) > 2;
    }, relBefore ? async (o) => { const v = rel(await scene(o.page), img.h, ref); return !v || Math.hypot(v[0] - relBefore[0], v[1] - relBefore[1]) > 1; } : null);
    if (r.ownerMs === null) {
      const now = (await ownerOf(ctx, u).items()).find((i) => i.id === before[0].id);
      const recent = ctx.events.slice(-12).map((e) => `${e.t}s ${e.who ?? ''} ${e.action ?? e.type} ${e.h ?? ''}${e.text ? ` "${String(e.text).slice(0, 16)}"` : ''}`);
      fail('move-not-on-owner', u.name, `image ${img.h.slice(0, 8)} (${before[0].id}) dragged ${dx.toFixed(0)},${dy.toFixed(0)} px, moved on this page, owner still at ${now ? `${now.x},${now.y}` : 'gone'} after 20 s; recent: ${recent.join(' | ')}`);
    }
  },
  // Select an image and drag its bottom-right handle.
  async resize(u, ctx) {
    await u.closeEditing();
    const s = await scene(u.page);
    const imgs = s.images.filter((i) => u.inside({ x: i.cx, y: i.cy }, s.rect) && Math.abs(i.rot) < 0.01 && Math.min(i.sw, i.sh) >= 48);
    if (!imgs.length) return 'skip';
    const img = pick(imgs);
    const box = await u.clickImage(img);
    if (!box || box.w < 30 || box.h < 30) return 'skip';
    const corner = { x: box.x + box.w, y: box.y + box.h };
    if (!u.inside(corner, s.rect)) return 'skip';
    const before = (await ownerOf(ctx, u).items()).filter((i) => i.asset === img.h);
    const k = between(-0.3, 0.4);
    await u.drag(corner, box.w * k, box.h * k);
    const t0 = Date.now();
    if (before.length !== 1 || Math.abs(k) < 0.1) return;
    ev('target', { who: u.name, action: 'resize', h: img.h.slice(0, 8), id: before[0].id, k });
    const r = await track('resize', u, ctx, t0, async () => {
      const now = (await ownerOf(ctx, u).items()).find((i) => i.id === before[0].id);
      return !now || Math.abs(now.width - before[0].width) > 2;
    }, null);
    if (r.ownerMs === null) fail('resize-not-on-owner', u.name, `image ${img.h.slice(0, 8)} resized by ${(k * 100).toFixed(0)} % but not on the owner`);
  },
  // Delete an image, sometimes undo right away.
  async deleteUndo(u, ctx) {
    await u.closeEditing();
    const s = await scene(u.page);
    // Big enough to grab its middle, not a handle (a person zooms in first).
    const imgs = s.images.filter((i) => u.inside({ x: i.cx, y: i.cy }, s.rect) && Math.min(i.sw, i.sh) >= 48);
    if (imgs.length < 2) return 'skip'; // keep the board alive
    const img = pick(imgs);
    const before = (await ownerOf(ctx, u).items()).filter((i) => i.asset === img.h);
    if (Math.abs(img.rot) > 0.01 || !(await u.clickImage(img))) return 'skip';
    await u.page.keyboard.press('Delete');
    const t0 = Date.now();
    if (before.length !== 1) return;
    await sleep(300);
    if ((await scene(u.page)).images.some((i) => i.h === img.h)) return 'skip'; // locked: the page kept it too
    ev('target', { who: u.name, action: 'delete', h: img.h.slice(0, 8), id: before[0].id });
    const r = await track('delete', u, ctx, t0, async () => !(await ownerOf(ctx, u).items()).some((i) => i.id === before[0].id),
      async (o) => !(await scene(o.page)).images.some((i) => i.h === img.h));
    if (r.ownerMs === null) return fail('delete-not-on-owner', u.name, `image ${img.h.slice(0, 8)} deleted but still on the owner`);
    if (rnd() < 0.5) {
      await u.page.keyboard.press(`${u.mod}+z`);
      const t1 = Date.now();
      ev('target', { who: u.name, action: 'undoDelete', h: img.h.slice(0, 8), id: before[0].id });
      const b = await track('undo', u, ctx, t1, async () => (await ownerOf(ctx, u).items()).some((i) => i.id === before[0].id),
        async (o) => (await scene(o.page)).images.some((i) => i.h === img.h));
      if (b.ownerMs === null) fail('undo-not-on-owner', u.name, `undo of the delete of ${img.h.slice(0, 8)} did not bring it back on the owner`);
      count(u.name, 'undoDelete');
    }
  },
  // Drop a new image file from "the desktop".
  async dropImage(u, ctx) {
    await u.closeEditing();
    const png = makePng(Math.floor(between(60, 360)), Math.floor(between(60, 300)));
    const at = await u.randomPoint();
    const before = new Set((await ownerOf(ctx, u).items()).map((i) => i.id));
    await u.page.evaluate(({ b64, at }) => {
      const bin = atob(b64); const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      const dt = new DataTransfer();
      dt.items.add(new File([bytes], `drop-${Date.now()}.png`, { type: 'image/png' }));
      const canvas = window.__miref.viewer.root.querySelector('.miref-canvas');
      for (const type of ['dragenter', 'dragover', 'drop']) canvas.dispatchEvent(new DragEvent(type, { dataTransfer: dt, clientX: at.x, clientY: at.y, bubbles: true, cancelable: true }));
    }, { b64: png.toString('base64'), at });
    const t0 = Date.now();
    let added = null;
    const r = await track('image item', u, ctx, t0, async () => Boolean(added = (await ownerOf(ctx, u).items()).find((i) => !before.has(i.id) && i.asset)), null, 30000);
    if (!added) return fail('image-not-on-owner', u.name, 'dropped image never appeared on the owner (30 s)');
    ev('target', { who: u.name, action: 'dropImage', h: added.asset.slice(0, 8), id: added.id, bytes: png.length });
    const b = await track('image bytes', u, ctx, t0, async () => (await ownerOf(ctx, u).cmd(`blob ${added.asset}`)).have,
      async (o) => (await scene(o.page)).images.some((i) => i.h === added.asset), 30000);
    if (b.ownerMs === null) return fail('image-bytes-not-on-owner', u.name, `image ${added.asset.slice(0, 8)} on the owner without its bytes after 30 s`);
    if (b.peerMs === null) fail('image-not-on-other-user', u.name, `image ${added.asset.slice(0, 8)} not on ${ctx.other(u).name}'s page after 30 s`);
    void r;
  },
  async pan(u) {
    await u.closeEditing();
    const p = await u.randomPoint();
    await u.page.mouse.move(p.x, p.y);
    for (let i = 0; i < 6; i++) { await u.page.mouse.wheel(between(-60, 60), between(-60, 60)); await sleep(30); }
  },
  async zoom(u) {
    await u.closeEditing();
    const p = await u.randomPoint();
    await u.page.mouse.move(p.x, p.y);
    const dir = rnd() < 0.5 ? -1 : 1;
    await u.page.keyboard.down('Control');
    for (let i = 0; i < 4; i++) { await u.page.mouse.wheel(0, dir * 40); await sleep(40); }
    await u.page.keyboard.up('Control');
  },
  async fitAll(u) { await u.closeEditing(); await u.page.keyboard.press('Home'); },
  async undoRedo(u) {
    await u.closeEditing();
    await u.page.keyboard.press(`${u.mod}+z`);
    await sleep(between(150, 600));
    if (rnd() < 0.7) await u.page.keyboard.press(`${u.mod}+Shift+z`);
  },
};
const WEIGHTS = { addNote: 14, editText: 6, move: 22, resize: 8, deleteUndo: 7, dropImage: 7, pan: 12, zoom: 8, fitAll: 4, undoRedo: 5 };
function chooseAction() {
  const total = Object.values(WEIGHTS).reduce((a, b) => a + b, 0);
  let r = rnd() * total;
  for (const [k, w] of Object.entries(WEIGHTS)) { r -= w; if (r <= 0) return k; }
  return 'pan';
}

// ------------------------------------------------------------------ checkpoint
async function settle(users, ms = 30000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const p = await Promise.all(users.map((u) => scene(u.page).then((s) => s.pending)));
    if (p.every((x) => !x.unsent && x.uploads.length === 0)) return true;
    await sleep(300);
  }
  return false;
}

async function checkpoint(ctx, n) {
  const { owner, users, desktop } = ctx;
  for (const u of users) await u.closeEditing();
  const settled = await settle(users);
  if (!settled) {
    const why = await Promise.all(users.map(async (u) => `${u.name}: state=${await u.page.locator('.miref-viewer').getAttribute('data-state')} pending=${JSON.stringify((await scene(u.page)).pending).slice(0, 160)}`));
    const st = await owner.cmd('state');
    fail('unsent-edits', 'all', `a page still has unsent edits or uploads after 30 s (${why.join(' | ')} | owner peers ${st.peers.length}, guests ${st.guests.length})`);
  }
  // Everything on screen: the page only draws what is in view.
  for (const u of users) await u.page.keyboard.press('Home');
  await sleep(2500); // the last owner updates reach every page
  const result = { n, t: stamp().trim(), ok: true, notes: {} };
  let items = await owner.items();
  const hostImgs = items.filter((i) => i.kind === 'image' && i.asset);
  const hostTexts = items.filter((i) => i.text && i.text.trim()).map((i) => i.text);
  result.owner = { items: items.length, images: hostImgs.length, texts: hostTexts.length };
  for (const u of users) {
    // Compare with retries: a late update may still be on its way.
    let problems = [];
    for (let attempt = 0; attempt < 8; attempt++) {
      items = await owner.items();
      const s = await scene(u.page);
      problems = [];
      const want = new Map(); for (const i of items.filter((i) => i.kind === 'image' && i.asset)) want.set(i.asset, (want.get(i.asset) ?? 0) + 1);
      const have = new Map(); for (const i of s.images) have.set(i.h, (have.get(i.h) ?? 0) + 1);
      for (const [h, c] of want) if ((have.get(h) ?? 0) < c) problems.push(`missing image ${h.slice(0, 8)} (${have.get(h) ?? 0}/${c})`);
      for (const [h, c] of have) if ((want.get(h) ?? 0) < c) problems.push(`extra image ${h.slice(0, 8)} (${c} drawn, owner has ${want.get(h) ?? 0})`);
      // Positions relative to one unrotated image that is unique on both sides.
      const uniq = [...want].filter(([h, c]) => c === 1 && have.get(h) === 1).map(([h]) => h);
      const ref = uniq.find((h) => { const hi = items.find((i) => i.asset === h); return hi && hi.rotation === 0; });
      if (ref) {
        const hb = items.find((i) => i.asset === ref), pb = s.images.find((i) => i.h === ref);
        for (const h of uniq) {
          const hi = items.find((i) => i.asset === h), pi = s.images.find((i) => i.h === h);
          if (hi.rotation !== 0) continue;
          const px = (pi.x - pb.x) / pb.s, py = (pi.y - pb.y) / pb.s;
          const d = Math.hypot(px - (hi.x - hb.x), py - (hi.y - hb.y));
          if (d > 1.5) problems.push(`image ${h.slice(0, 8)} at another place (${d.toFixed(1)} units off)`);
        }
      }
      const pageText = squash(s.texts.map((t) => t.text).join('\n'));
      for (const t of items.filter((i) => i.text && i.text.trim()).map((i) => i.text)) {
        const k = squash(t).slice(0, 16);
        if (k.length >= 4 && !pageText.includes(k)) problems.push(`text "${t.slice(0, 30)}" not drawn`);
      }
      if (!problems.length) break;
      await sleep(1500);
    }
    result.notes[u.name] = problems.length ? problems.slice(0, 8) : 'same as owner';
    if (problems.length) { result.ok = false; fail('pages-differ', u.name, `${problems.length} differences, e.g. ${problems.slice(0, 3).join('; ')}`); }
  }
  if (desktop) {
    const d = desktop.read();
    if (!d) { result.notes.desktop = 'no dump'; fail('desktop-no-dump', 'desktop', 'the desktop watcher wrote no board dump'); }
    else {
      let problems = [];
      for (let attempt = 0; attempt < 8; attempt++) {
        items = await owner.items();
        const dd = desktop.read() ?? [];
        problems = [];
        if (dd.length !== items.length) problems.push(`${dd.length} items, owner ${items.length}`);
        const dt = squash(dd.map((r) => r.text).join('\n'));
        for (const t of items.filter((i) => i.text && i.text.trim()).map((i) => i.text)) if (!dt.includes(squash(t).slice(0, 16))) problems.push(`text "${t.slice(0, 30)}" missing`);
        if (!problems.length) break;
        await sleep(2000);
      }
      result.notes.desktop = problems.length ? problems.slice(0, 6) : 'same as owner';
      if (problems.length) { result.ok = false; fail('desktop-differs', 'desktop', problems.slice(0, 3).join('; ')); }
      if (!desktop.alive()) { result.ok = false; fail('desktop-crashed', 'desktop', 'the desktop app is not running any more'); }
    }
  }
  for (const u of users) {
    const perf = await u.page.evaluate(() => {
      const p = window.__botPerf; const f = p.frames.slice().sort((a, b) => a - b);
      const q = (x) => (f.length ? Number(f[Math.min(f.length - 1, Math.floor(x * f.length))].toFixed(1)) : null);
      const st = window.__miref.viewer.player.stats();
      const out = { frames: f.length, p50: q(0.5), p95: q(0.95), p99: q(0.99), max: f.length ? Number(f[f.length - 1].toFixed(1)) : null,
        longTasks: p.long.length, longMs: Math.round(p.long.reduce((a, b) => a + b, 0)), longMax: Math.round(Math.max(0, ...p.long)),
        heapMB: performance.memory ? Math.round(performance.memory.usedJSHeapSize / 1048576) : null, gpuMB: Math.round((st.gpuBytes ?? 0) / 1048576), nodes: st.nodes };
      p.frames = []; p.long = []; return out;
    }).catch(() => null);
    if (perf) report.perf.push({ n, who: u.name, where: u.where, ...perf });
  }
  if (env.DESKTOP_SSH) {
    try {
      const out = execFileSync('ssh', [...env.DESKTOP_SSH.split(' ').filter(Boolean), "ps -Ao %cpu=,rss=,command= | grep -E 'miref-host|miref-gpui|chrome-headless-shell' | grep -v grep"], { encoding: 'utf8' });
      const groups = {};
      for (const line of out.trim().split('\n')) {
        const m = line.trim().match(/^([\d.]+)\s+(\d+)\s+(.*)$/); if (!m) continue;
        const g = /miref-host/.test(m[3]) ? 'owner (miref-host)' : /miref-gpui/.test(m[3]) ? 'desktop app' : 'browser B (Chromium)';
        groups[g] ??= { cpu: 0, rssMB: 0, procs: 0 }; groups[g].cpu += Number(m[1]); groups[g].rssMB += Number(m[2]) / 1024; groups[g].procs++;
      }
      for (const v of Object.values(groups)) { v.cpu = Math.round(v.cpu); v.rssMB = Math.round(v.rssMB); }
      report.resources.push({ n, ...groups });
    } catch { /* no sample */ }
  }
  report.checkpoints.push(result);
  log(`checkpoint ${n}: ${result.ok ? 'OK' : 'DIFF'} owner ${result.owner.items} items (${result.owner.images} images, ${result.owner.texts} texts)`);
  for (const u of users) await u.page.screenshot({ path: join(OUT, `cp${n}-${u.name}.png`) }).catch(() => {});
}

// ------------------------------------------------------------------ main
async function openUser(name, browser, viewport, link, where) {
  const context = await browser.newContext({ viewport, deviceScaleFactor: 1 });
  // KEEPER: named guests ("Bot A"), so `remove-guest` can find one in the owner's guest list.
  if (env.KEEPER === '1') await context.addInitScript((n) => { window.mirefBoot = { base: '/', build: 'e2e', askName: async () => n, hide() {}, fail() {} }; }, `Bot ${name}`);
  const page = await context.newPage();
  const errs = [];
  page.on('pageerror', (e) => { errs.push(String(e)); fail('page-error', name, String(e).slice(0, 200)); });
  page.on('console', (m) => { if (m.type() === 'error' && !/favicon|Failed to load resource/.test(m.text())) report.errors.push({ who: name, t: stamp().trim(), text: m.text().slice(0, 300) }); });
  // REAL_ORIGIN=1: open the real https://miref.e18.us/b/… address (a release wasm accepts only those links) and serve
  // every request to that origin from the local build instead.
  if (env.REAL_ORIGIN === '1') {
    await context.route('https://miref.e18.us/**', async (route) => {
      const u = new URL(route.request().url());
      const res = await route.fetch({ url: `${BASE}${u.pathname.startsWith('/b/') ? '/b/x' : u.pathname}${u.search}` });
      await route.fulfill({ response: res });
    });
  }
  const tOpen = Date.now();
  await page.goto(env.REAL_ORIGIN === '1' ? link : `${BASE}/b/${link.slice(link.indexOf('/b/') + 3)}`);
  const tLoaded = Date.now();
  // KEEPER_WANT=<n>: also time until the page's scene holds n items (images + texts).
  let itemsMs = null, viewerMs = null; // viewerMs: the viewer (wasm) has started, before any board data
  const want = Number(env.KEEPER_WANT ?? 0);
  const itemsSeen = want ? (async () => {
    for (const end = Date.now() + 120000; Date.now() < end; await sleep(50)) {
      const k = await page.evaluate(() => { const v = window.__miref?.viewer; let k = v ? 0 : -1; if (v) for (const n of v.player.scene.nodes.values()) if (n.content && (n.content.op === 4 || n.content.op === 5)) k++; return k; }).catch(() => -1);
      if (k >= 0 && viewerMs === null) {
        viewerMs = Date.now() - tOpen;
        // When each image file arrives (ms since the page started), so a slow "images drawn" can be told apart:
        // files late (download) or files in time and drawing late (decode / upload).
        await page.evaluate(() => {
          const p = window.__miref.viewer.player, ready = p.blobReady.bind(p);
          window.__blobAt = [];
          p.blobReady = (h) => { window.__blobAt.push(Math.round(performance.now())); return ready(h); };
          // ... and when each download ended (its bytes handed to the store), before IndexedDB has them.
          const b = window.__miref.viewer.platform.blobs, close = b.close.bind(b), open = b.open.bind(b);
          window.__closeAt = [];
          // Each download: [first bytes, done] (ms since the page started) and its size, for throughput.
          window.__dl = [];
          const dl = new Map();
          b.open = (board, hash, total) => { const id = open(board, hash, total); if (id >= 0) dl.set(id, { at: Math.round(performance.now()), bytes: total }); return id; };
          b.close = (sink, ok) => {
            const now = Math.round(performance.now()), d = dl.get(sink);
            dl.delete(sink);
            if (ok) { window.__closeAt.push(now); if (d) window.__dl.push([d.at, now, d.bytes]); }
            return close(sink, ok);
          };
        }).catch(() => {});
      }
      if (k >= want) { itemsMs = Date.now() - tOpen; return; }
    }
  })() : null;
  // A page that never paints says why (e.g. "not a miref board link": a PAGE_DIST wasm built without dev links).
  await page.locator('.miref-viewer[data-painted="true"]').waitFor({ timeout: 120000 }).catch(async (e) => {
    const said = await page.locator('body').innerText().catch(() => '');
    throw new Error(`[${name}] board never painted; the page says: ${said.trim().slice(0, 200) || '(nothing)'}\n${e.message}`);
  });
  const tPainted = Date.now();
  // With every member device offline a kept board is "offline" (not waiting), which is fine in KEEPER mode.
  await page.locator(env.KEEPER === '1' ? '.miref-viewer[data-state="live"], .miref-viewer[data-state="offline"]' : '.miref-viewer[data-state="live"]').waitFor({ timeout: 120000 });
  const liveMs = Date.now() - tOpen;
  await itemsSeen;
  report.open[name] = { where, pageLoadMs: tLoaded - tOpen, paintedMs: tPainted - tOpen, liveMs, ...(want ? { viewerMs, itemsMs } : {}) };
  report.open[name].gl = await page.evaluate(() => { const g = document.createElement('canvas').getContext('webgl2'); const e = g && g.getExtension('WEBGL_debug_renderer_info'); return e ? g.getParameter(e.UNMASKED_RENDERER_WEBGL) : '?'; }).catch(() => '?');
  log(`[${name}] WebGL: ${report.open[name].gl}`);
  log(`[${name}] open: page ${tLoaded - tOpen} ms, board painted ${tPainted - tOpen} ms, live ${Date.now() - tOpen} ms`);
  // Frame intervals and long tasks on the main thread, read and reset at every checkpoint.
  await page.evaluate(() => {
    const w = window; w.__botPerf = { frames: [], long: [] };
    let last = performance.now();
    const step = (t) => { w.__botPerf.frames.push(t - last); last = t; requestAnimationFrame(step); };
    requestAnimationFrame(step);
    try { new PerformanceObserver((l) => { for (const e of l.getEntries()) w.__botPerf.long.push(e.duration); }).observe({ type: 'longtask' }); } catch { /* no longtask */ }
  });
  await page.evaluate(() => {
    const w = window; w.__botToasts = [];
    const root = document.querySelector('.miref-panels-root') ?? document.body;
    new MutationObserver(() => { const t = root.innerText; if (/could not|failed|error|lỗi|không thể/i.test(t)) w.__botToasts.push(t.slice(0, 300)); })
      .observe(root, { subtree: true, childList: true, characterData: true });
  });
  const mod = (await page.evaluate(() => /Mac/.test(navigator.userAgent))) ? 'Meta' : 'Control';
  return new User(name, page, mod, where);
}

async function loop(u, ctx, until) {
  while (Date.now() < until) {
    while (u.paused) await sleep(100);
    await sleep(between(400, 2000));
    if (u.paused || Date.now() >= until) continue;
    const a = chooseAction();
    u.busy = true;
    const start = Date.now();
    try {
      const r = await ACTIONS[a](u, ctx);
      count(u.name, r === 'skip' ? `${a}(skipped)` : a);
      if (r !== 'skip') log(`[${u.name}] ${a} ${Date.now() - start} ms`);
    } catch (e) {
      fail('action-crashed', u.name, `${a}: ${String(e.message ?? e).split('\n')[0].slice(0, 200)}`);
      await u.page.screenshot({ path: join(OUT, `crash-${u.name}-${Date.now()}.png`) }).catch(() => {});
    } finally { u.busy = false; }
  }
}


// ------------------------------------------------------------------ PROBE: edit latency, measured in the pages
// PROBE=<n>: instead of random actions, each user types a short token into its own note n times (one at a time) and
// the other page reports the first animation frame where that text exists in its scene (shown or not). Times are
// read in each page (Date.now()), and the other machine's clock offset is measured over ssh. Two phases: idle, then
// with the owner adding a noise image every second (blob downloads through the relay at the same time).
function clockOffsetMs() {
  if (!env.DESKTOP_SSH) return 0;
  let best = null;
  for (let i = 0; i < 8; i++) {
    const before = Date.now();
    const remote = Number(execFileSync('ssh', [...env.DESKTOP_SSH.split(' ').filter(Boolean), "python3 -c 'import time;print(int(time.time()*1000))'"], { encoding: 'utf8' }).trim());
    const after = Date.now();
    if (!best || after - before < best.rtt) best = { rtt: after - before, off: remote - (before + after) / 2 };
  }
  log(`clock: other machine ${best.off >= 0 ? '+' : ''}${Math.round(best.off)} ms (ssh round trip ${best.rtt} ms)`);
  return best.off;
}
async function probe(ctx, n, withLoad = true) {
  const [A, B] = ctx.users;
  const off = clockOffsetMs();
  const clock = (u) => (u.where === 'other machine' ? off : 0); // page clock minus this machine's clock
  for (const u of [A, B]) {
    await u.closeEditing();
    await u.page.keyboard.press('Home');
    await u.dock('note').click();
    await u.click(await u.randomPoint());
    await u.page.locator('textarea, [contenteditable="true"]').first().waitFor({ state: 'attached', timeout: 4000 });
    await u.page.keyboard.insertText(`probe ${u.name} `);
  }
  await sleep(2000);
  const results = [];
  const phase = async (name) => {
    for (let i = 0; i < n; i++) {
      for (const [from, to] of [[A, B], [B, A]]) {
        const token = `${from.name}${name[0]}${i}q${Math.floor(rnd() * 1e6).toString(36)}`;
        await to.page.evaluate((tok) => {
          window.__probe = new Promise((res) => {
            const end = performance.now() + 15000;
            const f = () => {
              for (const nd of window.__miref.viewer.player.scene.nodes.values()) {
                const c = nd.content;
                if (c && c.op === 5 && c.runs && c.runs.map((r) => r.text).join('').includes(tok)) return res(Date.now());
              }
              if (performance.now() > end) return res(null);
              requestAnimationFrame(f);
            };
            f();
          });
        }, token);
        const sent = await from.page.evaluate((tok) => { const t = Date.now(); document.execCommand('insertText', false, tok + ' '); return t; }, token);
        const got = await to.page.evaluate(() => window.__probe);
        const ms = got === null ? null : Math.round(got - clock(to) - (sent - clock(from)));
        results.push({ phase: name, from: from.name, to: to.name, ms });
        ev('probe', { phase: name, from: from.name, to: to.name, ms });
        await sleep(between(300, 700));
      }
    }
  };
  await phase('idle');
  if (!withLoad) return probeSummary(results, ['idle']);
  let loading = true;
  const load = (async () => {
    const ssh = (c) => execFileSync('ssh', [...env.DESKTOP_SSH.split(' ').filter(Boolean), c], { encoding: 'utf8' });
    ssh("mkdir -p ~/miref-test/probe && cd ~/miref-test/probe && python3 -c \"\nimport os,zlib,struct\nfor k in range(40):\n  w=h=400\n  raw=b''.join(b'\\x00'+os.urandom(w*3) for _ in range(h))\n  c=lambda t,d: struct.pack('>I',len(d))+t+d+struct.pack('>I',zlib.crc32(t+d))\n  open(f'n{k}.png','wb').write(b'\\x89PNG\\r\\n\\x1a\\n'+c(b'IHDR',struct.pack('>IIBBBBB',w,h,8,2,0,0,0))+c(b'IDAT',zlib.compress(raw,1))+c(b'IEND',b''))\n\"");
    const home = ssh('echo $HOME').trim();
    for (let k = 0; loading && k < 40; k++) {
      await ctx.owner.cmd(`add-image ${home}/miref-test/probe/n${k}.png`).catch((e) => log(`add-image: ${e.message}`));
      await sleep(1000);
    }
  })();
  await phase('load');
  loading = false;
  await load;
  return probeSummary(results, ['idle', 'load']);
}
function probeSummary(results, phases) {
  report.probe = results;
  const pct = (a, q) => (a.length ? a[Math.min(a.length - 1, Math.floor(q * a.length))] : null);
  const out = {};
  for (const ph of phases) {
    for (const dir of ['A>B', 'B>A', 'both']) {
      const a = results.filter((r) => r.phase === ph && (dir === 'both' || `${r.from}>${r.to}` === dir));
      const ok = a.map((r) => r.ms).filter((v) => v !== null).sort((x, y) => x - y);
      out[`${ph} ${dir}`] = { n: ok.length, p50: pct(ok, 0.5), p95: pct(ok, 0.95), min: ok[0] ?? null, max: ok[ok.length - 1] ?? null, lost: a.length - ok.length };
      console.log(`probe ${ph} ${dir}: n=${ok.length} p50=${pct(ok, 0.5)} p95=${pct(ok, 0.95)} min=${ok[0]} max=${ok[ok.length - 1]} lost=${a.length - ok.length}`);
    }
  }
  return out;
}

const main = async () => {
  const pageServer = spawn('pnpm', ['exec', 'vite', 'preview', '--config', 'tests/e2e/vite.config.ts', '--outDir', env.PAGE_DIST, '--host', '127.0.0.1', '--port', String(PORT), '--strictPort'],
    { stdio: 'ignore', env: { ...env, VITE_CONFIG_NATIVE_IGNORE_WARNING: 'true' } });
  const data = join(tmpdir(), `miref-bot-host-${Date.now()}`);
  mkdirSync(data, { recursive: true });
  const owner = new Owner(['--data', data, '--relay', RELAY, '--role', 'edit', '--name', 'Board owner', '--title', 'User bot board']);
  let browsers = [], desktop = null;
  try {
    const link = (await owner.waitFor((l) => l.type === 'link', 60000, 'link')).url;
    log('owner link ready');
    await sleep(1500);
    // GPU=1: real GPU WebGL (ANGLE Metal) instead of SwiftShader, so frame times mean something.
    const gpu = env.GPU === '1' ? ['--use-angle=metal', '--enable-gpu', '--ignore-gpu-blocklist'] : [];
    const local = await chromium.launch({ args: ['--disable-features=LocalNetworkAccessChecks', ...gpu] });
    const remote = env.BROWSER_WS ? await chromium.connect(env.BROWSER_WS) : await chromium.launch({ args: ['--disable-features=LocalNetworkAccessChecks', ...gpu] });
    browsers = [local, remote];
    const A = await openUser('A', local, { width: 1440, height: 900 }, link, 'this machine');
    log('user A live (this machine)');
    const B = await openUser('B', remote, { width: 1280, height: 800 }, link, env.BROWSER_WS ? 'other machine' : 'this machine');
    log(`user B live (${env.BROWSER_WS ? 'other machine' : 'this machine'})`);
    if (env.DESKTOP_SSH) {
      const dir = env.DESKTOP_DIR ?? 'miref-test/app';
      const ssh = (c) => execFileSync('ssh', [...env.DESKTOP_SSH.split(' ').filter(Boolean), c], { encoding: 'utf8' });
      ssh(`pkill -f miref-gpui; cd ${dir} && rm -rf home-bot && mkdir home-bot && (MIREF_HOME=$PWD/home-bot nohup ./${env.DESKTOP_BIN ?? 'miref-gpui'} '${link}' > bot.log 2>&1 &)`);
      desktop = {
        // The app's saved board (written on every import), read with the dump_doc test tool next to it.
        read: () => { try { return JSON.parse(ssh(`${env.DESKTOP_DUMP ?? '~/miref-test/bin/dump_doc'} ${dir}/home-bot/boards/*/doc.loro 2>/dev/null || echo null`))?.items ?? null; } catch { return null; } },
        alive: () => ssh(`pgrep -f 'miref-gpui.*home-bot|${env.DESKTOP_BIN ?? 'miref-gpui'} ' >/dev/null || pgrep -x ${env.DESKTOP_BIN ?? 'miref-gpui'} >/dev/null && echo yes || echo no`).trim() === 'yes',
        stop: () => { try { ssh('pkill -f miref-gpui; true'); } catch { /* gone */ } },
      };
      log('desktop watcher started (other machine)');
    }
    const users = [A, B];
    const ctx = { owner, users, desktop, notes: new Set(), events: EVENTS, other: (u) => (u === A ? B : A) };
    await sleep(8000);
    await checkpoint(ctx, 0);
    if (env.PROBE) await probe(ctx, Number(env.PROBE));
    const until = Date.now() + (env.PROBE ? 0 : DURATION);
    const loops = users.map((u) => loop(u, ctx, until));
    let n = 1;
    while (Date.now() < until) {
      await sleep(Math.min(CHECK_EVERY, Math.max(0, until - Date.now())));
      if (Date.now() >= until) break;
      for (const u of users) u.paused = true;
      while (users.some((u) => u.busy)) await sleep(100);
      await checkpoint(ctx, n++);
      for (const u of users) u.paused = false;
    }
    await Promise.all(loops);
    await checkpoint(ctx, n);
    for (const u of users) {
      const toasts = await u.page.evaluate(() => window.__botToasts).catch(() => []);
      if (toasts.length) report.errors.push({ who: u.name, toasts: [...new Set(toasts)].slice(0, 5) });
    }
  } catch (e) {
    fail('bot', 'bot', String(e.message ?? e).slice(0, 300));
  } finally {
    report.finished = new Date().toISOString();
    report.fails = fails;
    const total = Object.entries(report.actions).filter(([k]) => !k.includes('skipped')).reduce((a, [, v]) => a + v, 0);
    report.summary = { actions: total, fails: fails.length, checkpoints: report.checkpoints.length, checkpointsOk: report.checkpoints.filter((c) => c.ok).length };
    const pct = (a, q) => (a.length ? a[Math.min(a.length - 1, Math.floor(q * a.length))] : null);
    const table = {};
    for (const r of report.latency) {
      for (const [k, label] of [['ownerMs', 'to owner'], ['peerMs', 'to other user']]) {
        if (k === 'peerMs' && r.peerMs === null && !['note', 'text edit', 'delete', 'undo', 'image bytes', 'move'].includes(r.kind)) continue;
        const key = `${r.kind} | ${r.where} | ${label}`;
        (table[key] ??= { ok: [], lost: 0 });
        if (r[k] === null) table[key].lost++; else table[key].ok.push(r[k]);
      }
    }
    report.latencySummary = Object.fromEntries(Object.entries(table).map(([k, v]) => {
      const a = v.ok.sort((x, y) => x - y);
      return [k, { n: a.length, lost: v.lost, p50: pct(a, 0.5), p95: pct(a, 0.95), max: a[a.length - 1] ?? null }];
    }));
    console.log('\nlatency (ms): kind | user where | to whom -> n, p50, p95, max, never');
    for (const [k, v] of Object.entries(report.latencySummary)) console.log(`  ${k.padEnd(48)} n=${String(v.n).padStart(3)} p50=${String(v.p50).padStart(5)} p95=${String(v.p95).padStart(5)} max=${String(v.max).padStart(5)} never=${v.lost}`);
    console.log('open:', JSON.stringify(report.open));
    for (const who of ['A', 'B']) {
      const ps = report.perf.filter((p) => p.who === who);
      if (!ps.length) continue;
      const worst = (k) => Math.max(...ps.map((p) => p[k] ?? 0));
      console.log(`perf ${who} (${ps[0].where}): frame p50 ${worst('p50')} ms, worst p95 ${worst('p95')} ms, worst p99 ${worst('p99')} ms, longest frame ${worst('max')} ms, long tasks ${ps.reduce((a, p) => a + p.longTasks, 0)} (${ps.reduce((a, p) => a + p.longMs, 0)} ms, longest ${worst('longMax')} ms), heap max ${worst('heapMB')} MB, GPU max ${worst('gpuMB')} MB`);
    }
    if (report.resources.length) {
      const keys = new Set(report.resources.flatMap((r) => Object.keys(r).filter((k) => k !== 'n')));
      for (const k of keys) {
        const v = report.resources.map((r) => r[k]).filter(Boolean);
        console.log(`other machine ${k}: CPU max ${Math.max(...v.map((x) => x.cpu))} %, RAM max ${Math.max(...v.map((x) => x.rssMB))} MB`);
      }
    }
    writeFileSync(join(OUT, 'report.json'), JSON.stringify(report, null, 2));
    log(`done: ${total} actions, ${report.summary.checkpointsOk}/${report.summary.checkpoints} checkpoints same, ${fails.length} failures; report ${OUT}/report.json`);
    desktop?.stop();
    owner.quit();
    for (const b of browsers) await b.close().catch(() => {});
    pageServer.kill();
    setTimeout(() => process.exit(fails.length ? 1 : 0), 3500);
  }
};

// KEEPER=1 (keeper-run.mjs) drives the same pieces in its own order.
const BOT = { env, OUT, RELAY, PORT, BASE, report, fails, fail, log, ev, sleep, rnd, makePng, scene, squash, poll, settle, Owner, openUser, loop, checkpoint, probe };
if (env.KEEPER === '1') import('./keeper-run.mjs').then((m) => m.keeperMain(BOT)); else main();

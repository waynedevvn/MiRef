// KEEPER=1 mode of user-bot.mjs: plan "Q2 qa-two-machines" of the board keeper.
//
//   keeper  miref-keeper serve on this machine (KEEPER_BIN), registered on RELAY, metrics on 127.0.0.1:KEEPER_METRICS
//   owner   miref-host --role edit --keeper <keeper> on this machine (HOST_BIN), stopped and started by the steps
//   pages   user A in a local browser, user B in BROWSER_WS (the other machine); KEEPER_PAGES=remote puts both there
//
// Steps 1-9 run in order; each ends PASS, FAIL or NOT RUN with its numbers (printed, and `keeper` in report.json).
// Env (besides user-bot's): KEEPER_BIN, KEEPER_ITEMS (default 200), KEEPER_IMAGES (default 50), KEEPER_BOT_S (random
// edits of step 3, default 300), PROBE (default 30), KEEPER_METRICS (port, default 33690), KEEPER_STEPS (e.g. "1,2,3"
// to stop early; the default is all).
// Live (Q3): KEEPER_ADDR=<node>@<relay> uses that keeper instead of spawning KEEPER_BIN; its files and metrics are read
// over `ssh KEEPER_SSH` with sudo (KEEPER_DATA, default /var/lib/miref-keeper; KEEPER_METRICS default 9091 there).
import { chromium } from '@playwright/test';
import { spawn, execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync, createWriteStream } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// Board coordinates of every image and text node on a page (camera taken out), in the shape of the host's `state`
// items, so a page can stand in for the stopped owner. Ids are the page's scene ids (only used within one page).
const READ_BOARD = () => {
  const v = window.__miref?.viewer;
  if (!v) return [];
  const nodes = v.player.scene.nodes;
  const inv = (m) => { const d = m[0] * m[3] - m[1] * m[2]; return [m[3] / d, -m[1] / d, -m[2] / d, m[0] / d, (m[2] * m[5] - m[3] * m[4]) / d, (m[1] * m[4] - m[0] * m[5]) / d]; };
  const mul = (a, b) => [a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1], a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3], a[0] * b[4] + a[2] * b[5] + a[4], a[1] * b[4] + a[3] * b[5] + a[5]];
  const out = [];
  for (const n of nodes.values()) {
    const c = n.content;
    if (!c || !((c.op === 4 && c.source) || (c.op === 5 && c.runs))) continue;
    let top = n;
    while (nodes.has(top.parent) && top.parent !== top.id) top = nodes.get(top.parent);
    const m = top === n ? n.world : mul(inv(top.world), n.world);
    const s = Math.hypot(m[0], m[1]);
    out.push({ id: n.id, kind: c.op === 4 ? 'image' : 'note', asset: c.op === 4 ? c.source : null, x: m[4], y: m[5],
      width: (c.width ?? 0) * s, height: (c.height ?? 0) * s, rotation: Math.abs(Math.atan2(m[1], m[0])) < 1e-6 ? 0 : Math.atan2(m[1], m[0]),
      text: c.op === 5 ? c.runs.map((r) => r.text).join('') : '' });
  }
  return out;
};

/** A page standing in for the owner (`items`, `cmd('state')`, `cmd('blob h')`) while the owner is stopped. */
class PageRef {
  lastAt = null;
  constructor(user) { this.user = user; }
  items() { return this.user.page.evaluate(READ_BOARD); }
  async cmd(line) {
    if (line === 'state') return { type: 'state', items: await this.items(), peers: [], guests: [] };
    // The page draws an item only with its bytes, so "has the item" is the closest a page can say.
    if (line.startsWith('blob ')) { const h = line.slice(5); return { have: (await this.items()).some((i) => i.asset === h) }; }
    throw new Error(`a page cannot run "${line}"`);
  }
}

/** Image downloads of a page (`[firstByteMs, doneMs, bytes]` each): bytes/s from the first byte to the last file, the
 * median time a file takes once its bytes flow, and the median wait between a file ending and the next one starting
 * on that stream (request round trip + our own per-image work; ref-sync runs `MAX_KEEPER_BLOBS` = 8 at once). A wait
 * well above the relay round trip (step 3 probe) is overhead of ours; bytes/s alone low means relay bandwidth. */
const STREAMS = 8;
export function downloadStats(dl) {
  if (!dl.length) return null;
  const med = (xs) => (xs.length ? [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)] : null);
  const opens = dl.map((d) => d[0]).sort((a, b) => a - b), closes = dl.map((d) => d[1]).sort((a, b) => a - b);
  const bytes = dl.reduce((n, d) => n + d[2], 0), span = closes.at(-1) - opens[0];
  return { files: dl.length, bytes, bytesPerS: span > 0 ? Math.round((bytes * 1000) / span) : null,
    fileMsP50: med(dl.map((d) => d[1] - d[0])), gapMsP50: med(opens.slice(STREAMS).map((o, i) => o - closes[i])) };
}

const exited = (proc) => (proc.exitCode !== null || proc.signalCode !== null ? Promise.resolve() : new Promise((r) => proc.once('exit', r)));

export async function keeperMain(bot) {
  const { env, OUT, RELAY, PORT, report, fails, fail, log, sleep, rnd, makePng, scene, squash, settle, Owner, openUser, loop, checkpoint, probe } = bot;
  const ITEMS = Number(env.KEEPER_ITEMS ?? 200), IMAGES = Number(env.KEEPER_IMAGES ?? 50);
  const LIVE = Boolean(env.KEEPER_ADDR), KDATA = env.KEEPER_DATA ?? '/var/lib/miref-keeper';
  const BOT_S = Number(env.KEEPER_BOT_S ?? 300), PROBE = Number(env.PROBE ?? 30), MPORT = Number(env.KEEPER_METRICS ?? (LIVE ? 9091 : 33690));
  const ONLY = env.KEEPER_STEPS ? new Set(env.KEEPER_STEPS.split(',').map(Number)) : null;
  const K = (report.keeper = { steps: {}, resources: [] });
  const step = (id, result, data = {}) => {
    K.steps[id] = { result, ...data };
    log(`STEP ${id}: ${result} ${JSON.stringify(data)}`);
    if (result === 'FAIL') fail(`step-${id}`, 'keeper', JSON.stringify(data).slice(0, 300));
  };
  const procs = [], browsers = [];
  const pageServer = spawn('pnpm', ['exec', 'vite', 'preview', '--config', 'tests/e2e/vite.config.ts', '--outDir', env.PAGE_DIST, '--host', '127.0.0.1', '--port', String(PORT), '--strictPort'],
    { stdio: 'ignore', env: { ...env, VITE_CONFIG_NATIVE_IGNORE_WARNING: 'true' } });

  // ---------------------------------------------------------------- keeper process
  // Live: a shell on the keeper's machine (sudo for its data folder).
  const ksh = (cmd) => execFileSync('ssh', [env.KEEPER_SSH ?? 'user@keeper-host', cmd], { encoding: 'utf8', timeout: 60000 });
  let kdata = null, keeper = null, kout = '';
  if (!LIVE) {
    const kdir = mkdtempSync(join(tmpdir(), 'miref-bot-keeper-'));
    writeFileSync(join(kdir, 'limits.json'), JSON.stringify({ min_disk_free_bytes: 0 }));
    kdata = join(kdir, 'data');
    const keeperLog = createWriteStream(join(OUT, 'keeper.log'));
    keeper = spawn(env.KEEPER_BIN, ['serve', '--data', kdata, '--key', join(kdir, 'node.key'), '--relay', RELAY, '--limits', join(kdir, 'limits.json'), '--metrics', `127.0.0.1:${MPORT}`],
      { stdio: 'pipe', env: { ...env, RUST_LOG: env.KEEPER_LOG ?? 'warn' } });
    procs.push(keeper);
    keeper.stderr.pipe(keeperLog);
    keeper.stdout.on('data', (c) => { kout += c; });
  }
  // Live: the board folders this run made (found by listing boards/ before and after step 1).
  const liveBoards = () => ksh(`sudo ls ${KDATA}/boards 2>/dev/null || true`).split(/\s+/).filter(Boolean);
  let boardsBefore = [], runBoards = [];
  const metrics = async () => {
    const body = LIVE ? ksh(`curl -s 127.0.0.1:${MPORT}/metrics`) : await (await fetch(`http://127.0.0.1:${MPORT}/metrics`)).text();
    const m = {};
    for (const l of body.split('\n')) { const r = l.match(/^(miref_keeper_[a-z_]+)(\{[^}]*\})?\s+([\d.e+]+)$/); if (r) m[r[1] + (r[2] ?? '')] = Number(r[3]); }
    return m;
  };
  const refusals = (m) => Object.entries(m).filter(([k]) => k.startsWith('miref_keeper_refusals_total')).reduce((a, [, v]) => a + v, 0);
  const resources = async (at) => {
    const ps = LIVE ? ksh('ps -o %cpu=,rss=,time= -p "$(pgrep -xo miref-keeper)"') : execFileSync('ps', ['-o', '%cpu=,rss=,time=', '-p', String(keeper.pid)], { encoding: 'utf8' });
    const [cpu, rss, time] = ps.trim().split(/\s+/);
    // ps time is [[dd-]hh:]mm:ss
    const t = time.replace('-', ':').split(':').map(Number); const cpuS = t.reduce((a, v, i) => a * (i === 1 && t.length === 4 ? 24 : 60) + v, 0);
    // Live: only this run's board folders (the keeper may hold other boards).
    const duOut = LIVE ? (runBoards.length ? ksh(`sudo du -sck ${runBoards.map((b) => `${KDATA}/boards/${b}`).join(' ')} | tail -1`) : '0') : execFileSync('du', ['-sk', kdata], { encoding: 'utf8' });
    const du = Number(duOut.split(/\s+/)[0]) * 1024;
    const m = await metrics().catch(() => ({}));
    const r = { at, cpuNow: Number(cpu), cpuSeconds: cpuS, rssMB: Math.round(Number(rss) / 1024), folderMB: +(du / 1048576).toFixed(1),
      bytesSent: m.miref_keeper_bytes_sent_month ?? null, storedBytes: m.miref_keeper_stored_bytes ?? null, diskFree: m.miref_keeper_disk_free_bytes ?? null, connections: m.miref_keeper_connections_accepted_total ?? null, refusals: refusals(m) };
    K.resources.push(r);
    log(`keeper @${at}: ${JSON.stringify(r)}`);
    return r;
  };

  // ---------------------------------------------------------------- owner process
  const odata = join(tmpdir(), `miref-bot-owner-${Date.now()}`);
  mkdirSync(odata, { recursive: true });
  const ownerArgs = (extra) => ['--data', odata, '--relay', RELAY, '--role', 'edit', '--name', 'Board owner', '--title', 'Keeper bot board', ...extra];
  let owner = null;
  const startOwner = async (extra) => {
    owner = new Owner(ownerArgs(extra));
    procs.push(owner.proc);
    await owner.waitFor((l) => l.type === 'ready', 60000, 'owner ready');
    return owner;
  };
  const stopOwner = async () => {
    if (!owner) return;
    const p = owner.proc; owner.quit(); await exited(p); owner = null;
  };
  // Differences between two boards: images as a multiset, and every note text of one side drawn on the other (a page
  // may split a note into several text nodes, so texts are matched inside all of the other side's text).
  // The host's `state` has no table cell text (cells are not `text`), so the page texts of the owner's tables are
  // learnt once in step 2, while the page must equal the owner, and left out of later comparisons.
  const tableTexts = new Set();
  const learnTableTexts = (page, host) => {
    if (!host.some((i) => /table/i.test(String(i.kind)) && !i.text)) return;
    const other = boardDiffBare(host);
    for (const i of page) if (i.text && wordsMissing(i.text, other)) tableTexts.add(i.text);
  };
  const boardDiffBare = (l) => squash(l.map((i) => `${i.text ?? ''}\n${i.name ?? ''}`).join('\n')).replace(/[^\p{L}\p{N}]+/gu, '');
  const wordsMissing = (text, other) => text.split(/[^\p{L}\p{N}]+/u).some((w) => w.length >= 3 && !other.includes(w));
  const boardDiff = (a, b) => {
    const out = [];
    const count = (l) => { const m = new Map(); for (const i of l) if (i.asset) m.set(i.asset, (m.get(i.asset) ?? 0) + 1); return m; };
    const ca = count(a), cb = count(b);
    for (const h of new Set([...ca.keys(), ...cb.keys()])) if (ca.get(h) !== cb.get(h)) out.push(`image ${h.slice(0, 8)} ${ca.get(h) ?? 0}/${cb.get(h) ?? 0}`);
    // Frame titles are item names on the host and drawn text on a page; letters and digits only.
    const ta = boardDiffBare(a), tb = boardDiffBare(b);
    for (const [l, other, side] of [[a, tb, 'first'], [b, ta, 'second']]) {
      // Word by word: a note may be one text on the host and several text nodes on a page.
      for (const i of l) if (i.text && !tableTexts.has(i.text) && wordsMissing(i.text, other)) out.push(`text of the ${side} side missing: "${i.text.slice(0, 30)}"`);
    }
    return out;
  };
  const run = (id) => !ONLY || ONLY.has(id);
  // `miref-host --lan-only` only skips choosing "internet", and the choice saved by an earlier run on the same folder
  // stays: save "lan" first, as the app's own LAN-only setting does. Normal starts choose "internet" again.
  const lanOnly = async () => {
    const f = join(odata, 'library', 'settings.json');
    const j = JSON.parse(readFileSync(f, 'utf8'));
    j.syncConnection = 'lan';
    writeFileSync(f, JSON.stringify(j));
    await startOwner(['--keeper', K.keeper, '--lan-only']);
  };

  let A, B, users, ctx, link, marker;
  try {
    const t = Date.now();
    for (; !LIVE && Date.now() - t < 30000 && kout.split('\n').filter((l) => l.trim()).length < 2; await sleep(100)) if (keeper.exitCode !== null) throw new Error('miref-keeper exited');
    const addr = LIVE ? env.KEEPER_ADDR : kout.split('\n').map((l) => l.trim()).filter(Boolean)[1];
    if (!addr) throw new Error('no keeper address');
    K.keeper = addr;
    log(`keeper ${addr.slice(0, 12)}… on ${RELAY}${LIVE ? ' (live)' : ''}`);
    if (LIVE) { boardsBefore = liveBoards(); K.boardsBefore = boardsBefore; await resources('before'); }

    // ---------------------------------------------------------------- 1. a board of 200 items / 50 images, kept
    await startOwner(['--keeper', addr]);
    link = (await owner.waitFor((l) => l.type === 'link', 60000, 'link')).url;
    const imgDir = join(OUT, 'images'); mkdirSync(imgDir, { recursive: true });
    // A new board starts with the starter items: add images, then notes, up to the totals.
    const st0 = (await owner.cmd('state')).items;
    const have0 = st0.filter((i) => i.asset).length;
    for (let i = 0; i < IMAGES - have0; i++) {
      const f = join(imgDir, `seed${i}.png`);
      writeFileSync(f, makePng(160 + Math.floor(rnd() * 240), 120 + Math.floor(rnd() * 200)));
      await owner.cmd(`add-image ${f}`);
    }
    for (let i = 0; i < ITEMS - Math.max(IMAGES, have0) - (st0.length - have0); i++) await owner.cmd(`note seed note ${i} owner text`);
    const tKeep = Date.now();
    await owner.cmd('keep on');
    let ks = null;
    for (const end = Date.now() + 300000; Date.now() < end; await sleep(250)) {
      ks = await owner.cmd('keep-state');
      if (ks.status === 'kept' && ks.images >= IMAGES) break;
    }
    const keptMs = Date.now() - tKeep;
    const st1 = await owner.cmd('state');
    const ok1 = ks?.status === 'kept' && ks.images >= IMAGES;
    if (LIVE) { runBoards = liveBoards().filter((b) => !boardsBefore.includes(b)); K.runBoards = runBoards; }
    step(1, ok1 ? 'PASS' : 'FAIL', { items: st1.items.length, images: st1.items.filter((i) => i.asset).length, keptMs, keepState: ks, ...(LIVE ? { keepIds: runBoards } : {}) });
    await resources('kept');
    if (!ok1) throw new Error('board not kept');
    // The pages open an edit link made now, as an owner shares a kept board: it carries `k=`, so a page opens it at
    // the keeper at once (the first link, made before `keep on`, has none and waits for the 4 s probe, spec 8.6).
    link = (await owner.cmd('link edit')).url;
    if (!link.includes('&k=')) throw new Error(`the edit link of a kept board has no k=: ${link}`);
    for (const end = Date.now() + 60000; Date.now() < end; await sleep(250)) {
      ks = await owner.cmd('keep-state');
      if (ks.status === 'kept') break;
    }
    if (ks.status !== 'kept') throw new Error(`not kept again with the new link listed: ${JSON.stringify(ks)}`);

    // ---------------------------------------------------------------- 2. owner stopped; both pages open the edit link
    await stopOwner();
    const ownerItems = st1.items;
    const gpu = env.GPU === '1' ? ['--use-angle=metal', '--enable-gpu', '--ignore-gpu-blocklist'] : [];
    const remote = env.BROWSER_WS ? await chromium.connect(env.BROWSER_WS) : null;
    const local = env.KEEPER_PAGES === 'remote' && remote ? remote : await chromium.launch({ args: ['--disable-features=LocalNetworkAccessChecks', ...gpu] });
    browsers.push(local); if (remote && remote !== local) browsers.push(remote);
    // Live: a release wasm reads no keeper= (dev links only); it finds the keeper in the link's k= / its DEFAULT_KEEPER.
    const pageLink = LIVE ? link : `${link}&keeper=${addr}`;
    env.KEEPER_WANT = String(ownerItems.length);
    const whereA = local === remote ? 'other machine' : 'this machine';
    A = await openUser('A', local, { width: 1440, height: 900 }, pageLink, whereA);
    B = await openUser('B', remote ?? local, { width: 1280, height: 800 }, pageLink, remote ? 'other machine' : 'this machine');
    env.KEEPER_WANT = '';
    users = [A, B];
    const s2 = {};
    // Both pages at once, so one page's wait does not count against the other.
    await Promise.all(users.map(async (u) => {
      const tools = await u.dock('note').isVisible() && (await u.dock('note').getAttribute('aria-disabled')) !== 'true';
      await u.page.keyboard.press('Home');
      const t0 = Date.now();
      const drawn = await bot.poll('images drawn', 60000, () => u.page.evaluate((n) => window.__miref.viewer.player.stats().images >= n, IMAGES));
      const after = drawn ? Date.now() - t0 : null;
      // ms since the page started: all images drawn, and when the image files arrived (first, half, all).
      const at = await u.page.evaluate(() => ({ now: Math.round(performance.now()), files: window.__blobAt ?? [], got: window.__closeAt ?? [], dl: window.__dl ?? [] }));
      const f = at.files, q = (x) => (f.length ? f[Math.min(f.length - 1, Math.floor(x * (f.length - 1)))] : null);
      s2[u.name] = { where: u.where, ...report.open[u.name], editTools: tools, imagesDrawnAfterHomeMs: after,
        imagesDrawnMs: drawn ? at.now : null, imageFiles: { n: f.length, firstMs: q(0), halfMs: q(0.5), lastMs: q(1), at: f, downloadedAt: at.got },
        download: downloadStats(at.dl) };
    }));
    for (const u of users) {
      const board = await new PageRef(u).items();
      learnTableTexts(board, ownerItems);
      Object.assign(s2[u.name], { diffFromOwner: boardDiff(board, ownerItems).slice(0, 5), state: await u.page.locator('.miref-viewer').getAttribute('data-state') });
    }
    // Items within 3 s of the viewer running: the wasm viewer's own start-up (`viewerMs`) is the same with or
    // without a keeper and is 2 s on an old Intel MacBook, so it is left out of the keeper's goal.
    // Live: also open the link once on the real site (its own boot page and bundle, not routed), which has no
    // window.__miref: painted, its state and the note tool are what it can tell.
    if (LIVE) {
      const c = await local.newContext({ viewport: { width: 1280, height: 800 } });
      await c.addInitScript(() => { try { localStorage.setItem('miref:b-open', 'browser'); } catch { /* none */ } });
      const p = await c.newPage();
      const t0 = Date.now();
      await p.goto(link);
      const r = {};
      try {
        await p.locator('#guest-name').waitFor({ state: 'visible', timeout: 30000 });
        await p.locator('#guest-name').fill('Bot live');
        await p.locator('#guest-name').press('Enter');
        await p.locator('.miref-viewer[data-painted="true"]').waitFor({ timeout: 60000 });
        r.paintedMs = Date.now() - t0;
        r.state = await p.locator('.miref-viewer').getAttribute('data-state');
        r.build = await p.locator('meta[name="miref-web"]').getAttribute('data-build');
        const note = p.locator('[data-panel="dock"] [data-node-id="dock:note"]').first();
        r.noteTool = await note.isVisible() && (await note.getAttribute('aria-disabled')) !== 'true';
        await p.screenshot({ path: join(OUT, 'step2-live-site.png') });
      } catch (e) { r.error = String(e.message ?? e).slice(0, 200); }
      s2.liveSite = r;
      await c.close();
    }
    const ok2 = (!LIVE || (s2.liveSite.paintedMs && ['live', 'offline'].includes(s2.liveSite.state) && s2.liveSite.noteTool)) && users.every((u) => s2[u.name].itemsMs !== null && s2[u.name].itemsMs - (s2[u.name].viewerMs ?? 0) <= 3000 && s2[u.name].editTools && s2[u.name].imagesDrawnAfterHomeMs !== null && !s2[u.name].diffFromOwner.length);
    step(2, ok2 ? 'PASS' : 'FAIL', { ...s2, tableTextsNotCompared: tableTexts.size });

    // ---------------------------------------------------------------- 3. PROBE + random edits, owner still stopped
    ctx = { owner: new PageRef(A), ownerFor: (u) => new PageRef(u === A ? B : A), users, desktop: null, notes: new Set(), events: [], other: (u) => (u === A ? B : A) };
    if (run(3)) {
      await sleep(3000);
      const p3 = await probe(ctx, PROBE, false);
      const cpBefore = report.checkpoints.length, failsBefore = fails.length;
      const until = Date.now() + BOT_S * 1000;
      const loops = users.map((u) => loop(u, ctx, until));
      let n = 1;
      while (Date.now() < until) {
        await sleep(Math.min(Number(env.CHECK_S ?? 60) * 1000, Math.max(0, until - Date.now())));
        if (Date.now() >= until) break;
        for (const u of users) u.paused = true;
        while (users.some((u) => u.busy)) await sleep(100);
        await checkpoint(ctx, n++);
        for (const u of users) u.paused = false;
      }
      await Promise.all(loops);
      await checkpoint(ctx, n);
      const cps = report.checkpoints.slice(cpBefore);
      const both = p3['idle both'];
      step(3, both.p50 !== null && both.p50 <= 400 && cps.every((c) => c.ok) ? 'PASS' : 'FAIL',
        { probe: p3, checkpoints: `${cps.filter((c) => c.ok).length}/${cps.length} equal`, botFails: fails.slice(failsBefore).map((f) => f.kind) });
      await resources('after bot');
    } else step(3, 'NOT RUN', { why: 'KEEPER_STEPS' });

    // ---------------------------------------------------------------- 4. an offline owner note (LAN-only: no route)
    const offlineNote = `owner offline note ${Math.floor(rnd() * 1e9).toString(36)}`;
    // --lan-only: no relay, so neither the keeper nor the pages (browsers reach peers only through the relay) can
    // see this run. A wrong --keeper alone would still put the owner's node on the relay, where the pages find it.
    await lanOnly();
    await owner.cmd(`note ${offlineNote}`);
    const lanKs = await owner.cmd('keep-state');
    await stopOwner();
    await sleep(1500);
    const leaked = (await Promise.all(users.map(async (u) => squash((await scene(u.page)).texts.map((x) => x.text).join('')).includes(squash(offlineNote))))).some(Boolean);
    step(4, leaked ? 'FAIL' : 'PASS', { note: offlineNote, keepState: lanKs.status, reachedPagesEarly: leaked });

    // ---------------------------------------------------------------- 5. owner back: everything within 5 s
    for (const u of users) await u.closeEditing();
    await settle(users);
    const want = await new PageRef(A).items();
    const t5 = Date.now();
    await startOwner(['--keeper', addr]);
    const ready5 = Date.now() - t5;
    const seen = { ownerSameAsPagesMs: null, pageA_noteMs: null, pageB_noteMs: null };
    const timesOf = () => [seen.ownerSameAsPagesMs, seen.pageA_noteMs, seen.pageB_noteMs];
    // What the owner sees while the pages catch up: direct peers and its keep status, on each change.
    const timeline = [];
    const note5 = async (st) => {
      const at = { ms: Date.now() - t5, peers: st.peers.map((p) => p.name).sort().join(','), keep: (await owner.cmd('keep-state')).status };
      const last = timeline.at(-1);
      if (!last || last.peers !== at.peers || last.keep !== at.keep) timeline.push(at);
    };
    // One loop per watcher: a busy owner (it answers commands only between batches of keeper frames) must not
    // delay the pages' times, and the reverse.
    const end5 = t5 + 30000;
    const watchOwner = async () => {
      for (; Date.now() < end5 && seen.ownerSameAsPagesMs === null; await sleep(100)) {
        const st = await owner.cmd('state');
        await note5(st);
        seen.lastDiff = boardDiff(st.items, [...want, { text: offlineNote }]).slice(0, 5);
        if (!seen.lastDiff.length) seen.ownerSameAsPagesMs = Date.now() - t5;
      }
    };
    const watchPage = async (u) => {
      const k = `page${u.name}_noteMs`;
      for (; Date.now() < end5 && seen[k] === null; await sleep(100)) {
        if (squash((await scene(u.page)).texts.map((x) => x.text).join('')).includes(squash(offlineNote))) seen[k] = Date.now() - t5;
      }
    };
    await Promise.all([watchOwner(), ...users.map(watchPage)]);
    // Same board, item for item (images, places, texts): user-bot's checkpoint against the owner.
    ctx.owner = owner; ctx.ownerFor = null;
    const cp5 = report.checkpoints.length;
    await checkpoint(ctx, 'owner back');
    const hash = (await owner.cmd('doc-hash'));
    // The owner's keeper traffic (frames in/out, runs merged, `us` = core time), on the bot's clock (ms since t5).
    const ks5 = await owner.cmd('keep-state');
    const shift = Date.now() - t5 - (ks5.ms ?? 0);
    const ownerTrace = (ks5.trace ?? []).map((l) => ({ ...l, ms: l.ms + shift, lastMs: l.lastMs + shift }));
    step(5, timesOf().every((v) => v !== null && v <= 5000) && report.checkpoints[cp5]?.ok ? 'PASS' : 'FAIL',
      { ownerReadyMs: ready5, ...seen, checkpoint: report.checkpoints[cp5]?.notes, ownerDocHash: hash.hash ?? hash, timeline, ownerTrace });

    // ---------------------------------------------------------------- 6a. PROBE with the owner online (keeper on)
    const p6 = await probe(ctx, PROBE, false);
    K.probeOwnerOnline = p6;

    // ---------------------------------------------------------------- 7. remove-guest B while A edits
    if (run(7)) {
      const st = await owner.cmd('state');
      const bNode = st.guests.find((g) => g.name === 'Bot B')?.node;
      const m0 = await metrics();
      const until = Date.now() + 60000;
      // B is about to lose access: A's edits are checked on the owner only (A stands in as "the other user").
      ctx.other = () => A;
      const loopA = loop(A, ctx, until);
      await sleep(10000);
      const t7 = Date.now();
      if (bNode) await owner.cmd(`remove-guest ${bNode}`);
      const denied = bNode && await B.page.locator('.miref-viewer[data-state="denied"]').waitFor({ timeout: 30000 }).then(() => Date.now() - t7, () => null);
      await loopA;
      ctx.users = [A];
      const cp7 = report.checkpoints.length;
      await checkpoint(ctx, 'after remove-guest');
      ctx.users = users; ctx.other = (u) => (u === A ? B : A);
      const m1 = await metrics();
      step(7, bNode && denied !== null && report.checkpoints[cp7]?.ok ? 'PASS' : 'FAIL',
        { removed: bNode ? bNode.slice(0, 12) : 'Bot B not in the guest list', guests: st.guests.map((g) => g.name), deniedMs: denied,
          ownerSameAsA: report.checkpoints[cp7]?.ok, keeperRefusalsDelta: refusals(m1) - refusals(m0) });
    } else step(7, 'NOT RUN', { why: 'KEEPER_STEPS' });

    // ---------------------------------------------------------------- 8. a marker typed by the bot is not on the keeper's disk
    marker = `MARKER${Math.floor(rnd() * 1e12).toString(36).toUpperCase()}`;
    await A.closeEditing();
    await A.page.keyboard.press('Home');
    await A.dock('note').click();
    await A.click(await A.randomPoint());
    await A.page.locator('textarea, [contenteditable="true"]').first().waitFor({ state: 'attached', timeout: 4000 });
    await A.page.keyboard.insertText(`${marker} secret`);
    await A.closeEditing();
    const onOwner = await bot.poll('marker on the owner', 20000, async () => (await owner.items()).some((i) => i.text?.includes(marker)));
    let ks8;
    for (const end = Date.now() + 60000; Date.now() < end; await sleep(500)) { ks8 = await owner.cmd('keep-state'); if (ks8.status === 'kept') break; }
    await sleep(3000);
    // Live: grep over ssh in this run's board folders (needles are letters, digits and spaces).
    const grepDirs = () => (LIVE ? runBoards.map((b) => `${KDATA}/boards/${b}`).join(' ') : '');
    const grep = (needle) => {
      try { return LIVE ? ksh(`sudo grep -r -a -l -F '${needle}' ${grepDirs()}`).trim() : execFileSync('grep', ['-r', '-a', '-l', '-F', needle, kdata], { encoding: 'utf8' }).trim(); } catch (e) { return e.status === 1 ? '' : `grep failed: ${e.message}`; }
    };
    if (LIVE && !runBoards.length) throw new Error('no board folder of this run on the keeper to grep');
    const filesSearched = LIVE ? Number(ksh(`sudo find ${grepDirs()} -type f | wc -l`).trim()) : null;
    const found = grep(marker), foundSeed = grep('seed note 7 owner text'), foundOffline = grep(offlineNote);
    step(8, onOwner && !found && !foundSeed && !foundOffline ? 'PASS' : 'FAIL',
      { marker, markerOnOwner: Boolean(onOwner), keepState: ks8?.status, filesWithMarker: found || 'none', filesWithSeedNote: foundSeed || 'none', filesWithOfflineNote: foundOffline || 'none', ...(LIVE ? { filesSearched } : {}) });
    await resources('after marker');

    // ---------------------------------------------------------------- 6b. the same PROBE without any keeper
    if (run(6)) {
      await stopOwner();
      for (const b of browsers) for (const c of b.contexts()) await c.close().catch(() => {});
      await startOwner([]);
      await sleep(1500);
      A = await openUser('A', local, { width: 1440, height: 900 }, link, whereA);
      B = await openUser('B', remote ?? local, { width: 1280, height: 800 }, link, remote ? 'other machine' : 'this machine');
      users = [A, B];
      ctx = { owner, users, desktop: null, notes: new Set(), events: [], other: (u) => (u === A ? B : A) };
      await sleep(3000);
      const p6b = await probe(ctx, PROBE, false);
      K.probeNoKeeper = p6b;
      // One-sided: only a keeper that makes it slower fails. Probe noise between two runs is ~10 ms.
      const d = p6['idle both'].p50 - p6b['idle both'].p50;
      const allowMs = Math.max(10, 0.1 * p6b['idle both'].p50);
      step(6, d <= allowMs ? 'PASS' : 'FAIL', { withKeeper: p6['idle both'], withoutKeeper: p6b['idle both'], p50DiffMs: d, allowMs });
      for (const b of browsers) for (const c of b.contexts()) await c.close().catch(() => {});
    } else step(6, 'NOT RUN', { why: 'KEEPER_STEPS', withKeeper: p6['idle both'] });

    // ---------------------------------------------------------------- 9. a LAN-only owner never connects to the keeper
    // A control window with nothing running first: a connection counted there is not the LAN-only owner's.
    await stopOwner();
    if (run(9)) {
    await sleep(5000);
    const conns = async () => (await metrics()).miref_keeper_connections_accepted_total;
    const c0 = await conns();
    await sleep(20000);
    const c1 = await conns();
    await lanOnly();
    await owner.cmd(`note lan-only note ${Date.now()}`);
    const ks9 = await owner.cmd('keep-state');
    await sleep(20000);
    const c2 = await conns();
    await stopOwner();
    step(9, c2 === c1 ? 'PASS' : 'FAIL', { keepState: ks9.status, connectionsInControlWindow: c1 - c0, connectionsWhileLanOnlyOwnerRan: c2 - c1, windowS: 20 });
    } else step(9, 'NOT RUN', { why: 'KEEPER_STEPS' });
    K.end = await resources('end');
  } catch (e) {
    fail('keeper-bot', 'bot', String(e.stack ?? e).slice(0, 600));
  } finally {
    report.finished = new Date().toISOString();
    report.fails = fails;
    writeFileSync(join(OUT, 'report.json'), JSON.stringify(report, null, 2));
    console.log('\nQ2 keeper steps:');
    for (const [id, s] of Object.entries(K.steps)) console.log(`  ${id}: ${s.result}`);
    if (K.end) console.log(`keeper at the end: CPU ${K.end.cpuSeconds} s total, RSS ${K.end.rssMB} MB, folder ${K.end.folderMB} MB, bytes sent ${K.end.bytesSent}`);
    log(`report ${OUT}/report.json, keeper log ${OUT}/keeper.log`);
    if (owner) owner.quit();
    for (const b of browsers) await b.close().catch(() => {});
    keeper?.kill('SIGTERM');
    if (LIVE) log(`live keeper: this run's boards ${JSON.stringify(runBoards)} (remove with: sudo -u miref-keeper miref-keeper rm <id> --data ${KDATA})`);
    pageServer.kill();
    setTimeout(() => process.exit(fails.length ? 1 : 0), 3500);
  }
}

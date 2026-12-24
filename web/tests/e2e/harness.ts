// e2e harness: a local `iroh-relay --dev` (one per Playwright worker, restartable), `miref-host` processes (one or more
// per test, driven by their stdin JSON-line protocol, restartable on their data folder), a `miref-keeper` per test
// that needs one, and helpers that read the viewer through `window.__miref`.
import { test as base, expect, type BrowserContext, type Page } from '@playwright/test';
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createConnection } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// Each Playwright worker has its own relay on BASE + its parallel index. playwright.config.ts picks a free BASE per run
// (or takes MIREF_E2E_RELAY_PORT), so two runs on one machine do not collide.
const RELAY_BASE_PORT = Number(process.env.MIREF_E2E_RELAY_PORT ?? 3351);
const RELAY_BIN = process.env.IROH_RELAY ?? '';
const HOST_BIN = process.env.MIREF_HOST_BIN ?? '';
const KEEPER_BIN = process.env.MIREF_KEEPER_BIN ?? '';
export const configured = Boolean(RELAY_BIN && HOST_BIN);
export const keeperConfigured = configured && Boolean(KEEPER_BIN);

/** Chromium needs real host candidates for local WebRTC peers in the e2e environment. */
export const WEBRTC_CHROMIUM_ARGS = ['--disable-features=LocalNetworkAccessChecks,WebRtcHideLocalIpsWithMdns'];

declare global {
  interface Window {
    __rtcE2e?: { armClose(bytes: number): void; closed: boolean; sent: number; connections: number; events: string[] };
  }
}

/** E2e-only page setup. The failure injection exists only in pages opened by Playwright. */
export async function initWebRtc(context: BrowserContext, enabled: boolean, name: string): Promise<void> {
  await context.addInitScript(({ enabled, name }) => {
    localStorage.setItem('miref.webrtc', enabled ? '1' : '0');
    localStorage.setItem('miref.webrtc.stun', '');
    (window as any).mirefBoot = { base: '/', build: 'e2e', askName: async () => name, hide() {}, fail() {} };
    let remaining = -1;
    const state = { closed: false, sent: 0, connections: 0, events: [] as string[],
      armClose(bytes: number) { remaining = bytes; state.sent = 0; state.closed = false; } };
    window.__rtcE2e = state;
    const PeerConnection = window.RTCPeerConnection;
    window.RTCPeerConnection = class extends PeerConnection {
      constructor(configuration?: RTCConfiguration) {
        super(configuration);
        state.connections++;
        for (const event of ['connectionstatechange', 'iceconnectionstatechange', 'signalingstatechange']) {
          this.addEventListener(event, () => state.events.push(`${event}:${this.connectionState}:${this.iceConnectionState}:${this.signalingState}`));
        }
        this.addEventListener('datachannel', () => state.events.push('datachannel'));
      }
    };
    const proto = RTCDataChannel.prototype as unknown as { send(this: RTCDataChannel, data: string | ArrayBuffer | ArrayBufferView | Blob): void };
    const send = proto.send;
    proto.send = function(data) {
      send.call(this, data);
      if (remaining < 0 || this.label !== 'miref-quic-1') return;
      const size = typeof data === 'string' ? new TextEncoder().encode(data).length :
        data instanceof Blob ? data.size : data.byteLength;
      state.sent += size;
      remaining -= size;
      if (remaining <= 0) { remaining = -1; state.closed = true; this.close(); }
    };
  }, { enabled, name });
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

function portOpen(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const s = createConnection({ host: '127.0.0.1', port });
    s.once('connect', () => { s.destroy(); resolve(true); });
    s.once('error', () => resolve(false));
  });
}

async function until(what: string, ms: number, ok: () => Promise<boolean> | boolean): Promise<void> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await ok()) return;
    await sleep(100);
  }
  throw new Error(`timed out after ${ms} ms: ${what}`);
}

function exited(p: ChildProcessWithoutNullStreams): Promise<void> {
  if (p.exitCode !== null || p.signalCode !== null) return Promise.resolve();
  return new Promise((r) => p.once('exit', () => r()));
}

export class Relay {
  readonly url: string;
  constructor(readonly port: number) { this.url = `http://127.0.0.1:${port}`; }
  private proc: ChildProcessWithoutNullStreams | null = null;
  private dir = mkdtempSync(join(tmpdir(), 'miref-e2e-relay-'));

  async start(): Promise<void> {
    await until(`port ${this.port} free (another relay running?)`, 15000, async () => !(await portOpen(this.port)));
    const config = join(this.dir, 'relay.toml');
    writeFileSync(config, `http_bind_addr = "127.0.0.1:${this.port}"\nenable_quic_addr_discovery = false\nenable_metrics = false\n`);
    const proc = spawn(RELAY_BIN, ['--dev', '-c', config], { stdio: 'pipe' });
    this.proc = proc;
    let log = '';
    proc.stdout.resume();
    proc.stderr.on('data', (c: Buffer) => { log = (log + c.toString('utf8')).slice(-2000); });
    await until(`relay listening on ${this.port}`, 15000, () => {
      if (proc.exitCode !== null) throw new Error(`iroh-relay exited: ${log}`);
      return portOpen(this.port);
    });
  }

  async stop(): Promise<void> {
    const p = this.proc;
    this.proc = null;
    if (!p) return;
    p.kill('SIGKILL');
    await exited(p);
    await until('relay port closed', 10000, async () => !(await portOpen(this.port)));
  }

  async dispose(): Promise<void> {
    await this.stop();
    rmSync(this.dir, { recursive: true, force: true });
  }

  async restart(): Promise<void> {
    await this.stop();
    await this.start();
  }
}

/** One JSON line printed by miref-host. */
export type HostLine = Record<string, any> & { type: string };

export interface HostOptions {
  relay: string;
  role?: 'view' | 'edit';
  approval?: boolean;
  /** Reuse a data folder (a restarted host keeps its board and links). */
  data?: string;
  /** Keeper address `<node id>@<relay url>` (`--keeper`). */
  keeper?: string;
  /** Environment overrides for this host only. */
  env?: Record<string, string>;
}

export class Host {
  readonly lines: HostLine[] = [];
  /** Tail of the host's stderr (RUST_LOG=warn), for failure messages. */
  stderr = '';
  private proc!: ChildProcessWithoutNullStreams;
  private constructor(private opts: HostOptions, readonly data: string, private ownsData: boolean) {}

  private spawn(): void {
    const opts = this.opts;
    const args = ['--data', this.data, '--relay', opts.relay, '--role', opts.role ?? 'view'];
    if (opts.approval) args.push('--approval');
    if (opts.keeper) args.push('--keeper', opts.keeper);
    const proc = spawn(HOST_BIN, args, { stdio: 'pipe', env: { ...process.env, RUST_LOG: 'warn', ...opts.env } });
    this.proc = proc;
    let buf = '';
    proc.stdout.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      let nl: number;
      while ((nl = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (!line) continue;
        try { this.lines.push(JSON.parse(line)); } catch { /* not a JSON line */ }
      }
    });
    proc.stderr.on('data', (chunk: Buffer) => { this.stderr = (this.stderr + chunk.toString('utf8')).slice(-4000); });
  }

  static async start(opts: HostOptions): Promise<Host> {
    const owns = !opts.data;
    const data = opts.data ?? mkdtempSync(join(tmpdir(), 'miref-e2e-host-'));
    const host = new Host(opts, data, owns);
    host.spawn();
    await host.waitFor((l) => l.type === 'link', 30000, 'the first guest link');
    return host;
  }

  /** Starts the stopped host again on its data folder (same board, links and key); `lines` keeps the old ones. */
  async start(): Promise<void> {
    if (this.proc.exitCode === null && this.proc.signalCode === null) throw new Error('miref-host is still running');
    const from = this.lines.length;
    this.spawn();
    // A host that finds sharing on already (a restart) prints no new link line (Simple sharing): ready = it has its board
    // back, and its links are the ones in `lines` already.
    this.proc.stdin.write('state\n');
    await this.waitFor((l) => l.type === 'link' || (l.type === 'state' && l.hasBoard === true), 30000, 'the restarted host\'s board', from);
  }

  /** Waits for a line (seen from `from` on) matching `pred`. */
  async waitFor(pred: (l: HostLine) => boolean, ms = 15000, what = 'a host line', from = 0): Promise<HostLine> {
    let found: HostLine | undefined;
    try {
      await until(what, ms, () => {
        if (this.proc.exitCode !== null) throw new Error(`miref-host exited: ${this.stderr}`);
        found = this.lines.slice(from).find(pred);
        return Boolean(found);
      });
    } catch (e) {
      throw new Error(`${(e as Error).message}\nlast host lines: ${JSON.stringify(this.lines.slice(-5)).slice(0, 1500)}`);
    }
    return found!;
  }

  /** The first link the host printed, as a guest link (https://miref.e18.us/b/…). */
  get link(): string {
    return this.lines.find((l) => l.type === 'link')!.url as string;
  }

  /** Sends one command and returns its reply (`state` returns the state line). Throws on `ok: false`. */
  async cmd(line: string, ms = 15000): Promise<HostLine> {
    const word = line.split(/\s+/)[0];
    const from = this.lines.length;
    this.proc.stdin.write(`${line}\n`);
    const reply = await this.waitFor(
      (l) => (word === 'state' ? l.type === 'state' : l.type === 'reply' && l.cmd === word), ms, `reply to ${word}`, from);
    if (reply.type === 'reply' && reply.ok === false) throw new Error(`miref-host ${line}: ${reply.message}`);
    return reply;
  }

  state(): Promise<HostLine> { return this.cmd('state'); }

  async stop(): Promise<void> {
    if (this.proc.exitCode === null && this.proc.signalCode === null) {
      this.proc.stdin.write('quit\n');
      await Promise.race([exited(this.proc), sleep(3000)]);
      if (this.proc.exitCode === null) { this.proc.kill('SIGKILL'); await exited(this.proc); }
    }
  }

  async dispose(): Promise<void> {
    await this.stop();
    if (this.ownsData) rmSync(this.data, { recursive: true, force: true });
  }
}

/** The page address of a guest link on the local preview server (same path and fragment). */
export function localLink(url: string, baseURL: string): string {
  return `${baseURL}/b/${url.slice(url.indexOf('/b/') + 3)}`;
}

/**
 * A `miref-keeper serve` on a temporary folder, reached through the relay. Its address (`<node id>@<relay url>`) is
 * what `--keeper` and the page link's `keeper=` take.
 */
export class Keeper {
  readonly dir = mkdtempSync(join(tmpdir(), 'miref-e2e-keeper-'));
  addr = '';
  stderr = '';
  private proc: ChildProcessWithoutNullStreams | null = null;
  constructor(readonly relay: string) {}

  async start(): Promise<void> {
    // Default limits except the free-disk reserve: 20 GiB is the server's, a busy dev disk may have less.
    const limits = join(this.dir, 'limits.json');
    writeFileSync(limits, JSON.stringify({ min_disk_free_bytes: 256 * 1024 * 1024 }));
    const proc = spawn(KEEPER_BIN, ['serve', '--data', join(this.dir, 'data'), '--key', join(this.dir, 'node.key'),
      '--relay', this.relay, '--limits', limits], { stdio: 'pipe', env: { ...process.env, RUST_LOG: 'warn' } });
    this.proc = proc;
    // stdout: the node id, then the address.
    let out = '';
    proc.stdout.on('data', (c: Buffer) => { out += c.toString('utf8'); });
    proc.stderr.on('data', (c: Buffer) => { this.stderr = (this.stderr + c.toString('utf8')).slice(-4000); });
    await until('the keeper address', 30000, () => {
      if (proc.exitCode !== null) throw new Error(`miref-keeper exited: ${this.stderr}`);
      const lines = out.split('\n').map((l) => l.trim()).filter(Boolean);
      if (lines.length < 2) return false;
      this.addr = lines[1];
      return true;
    });
  }

  async stop(): Promise<void> {
    const p = this.proc;
    this.proc = null;
    if (!p || p.exitCode !== null || p.signalCode !== null) return;
    p.kill('SIGTERM');
    await Promise.race([exited(p), sleep(3000)]);
    if (p.exitCode === null && p.signalCode === null) { p.kill('SIGKILL'); await exited(p); }
  }

  async dispose(): Promise<void> {
    await this.stop();
    rmSync(this.dir, { recursive: true, force: true });
  }
}

/** `localLink` plus `keeper=<addr>`: the core of a dev-links build reads it from the link (spec 14.1). */
export function keeperLink(url: string, baseURL: string, keeper: string): string {
  return `${localLink(url, baseURL)}&keeper=${keeper}`;
}

// Spec 6.6 CSP for /b/*, plus the local dev relays (plain http/ws on loopback) in connect-src.
const LOCAL = 'http://127.0.0.1:* ws://127.0.0.1:*';
const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' blob: data:; media-src blob:; font-src 'self'; worker-src 'self' blob:; " +
  `connect-src 'self' https: wss: ${LOCAL}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`;

/** Serves /b/* with the production CSP. */
export async function withCsp(page: Page): Promise<void> {
  await page.route((u) => u.pathname.startsWith('/b/'), async (route) => {
    const res = await route.fetch();
    await route.fulfill({ response: res, headers: { ...res.headers(), 'content-security-policy': CSP } });
  });
}

export type ViewerState = 'idle' | 'connecting' | 'waiting' | 'live' | 'offline' | 'denied';

export const viewerRoot = (page: Page) => page.locator('.miref-viewer');

export async function expectState(page: Page, state: ViewerState | RegExp, timeout = 30000): Promise<void> {
  await expect(viewerRoot(page)).toHaveAttribute('data-state', state, { timeout });
}

export async function expectPainted(page: Page, timeout = 60000): Promise<void> {
  await expect(viewerRoot(page)).toHaveAttribute('data-painted', 'true', { timeout });
}

/** Opens a guest link and waits until the board is painted and live. */
export async function openLive(page: Page, url: string, baseURL: string): Promise<void> {
  await withCsp(page);
  await page.goto(localLink(url, baseURL));
  await expectPainted(page);
  await expectState(page, 'live');
}

export interface Stats {
  nodes: number; drawn: number; images: number; textRuns: number; frames: number; errors: number;
  textures: { textures: number; decoded: number; failed: number; missing: number };
}

export function stats(page: Page): Promise<Stats> {
  return page.evaluate(() => window.__miref!.viewer!.player.stats() as any);
}

export interface ImageBox { source: string; x: number; y: number; scale: number; shown: boolean }

/** Every image node on the canvas with its world position (screen px) and scale. */
export function images(page: Page): Promise<ImageBox[]> {
  return page.evaluate(() => {
    const out: { source: string; x: number; y: number; scale: number; shown: boolean }[] = [];
    for (const n of window.__miref!.viewer!.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string } | null;
      if (c && c.op === 4 && c.source) {
        out.push({ source: c.source, x: n.world[4], y: n.world[5], scale: Math.hypot(n.world[0], n.world[1]), shown: n.shown });
      }
    }
    return out;
  });
}

/** Text of the core's panels as drawn (DOM), for message checks. */
export function panelText(page: Page): Promise<string> {
  return page.locator('.miref-panels-root').innerText().catch(() => '');
}

/**
 * Counts the core's 1 Hz maintenance ticks (`app.tick`, driven by the render loop) from now on and returns a reader.
 * Lets a test wait for "at least one tick happened" instead of sleeping a second.
 */
export async function countTicks(page: Page): Promise<() => Promise<number>> {
  await page.evaluate(() => {
    const w = window as unknown as { __mirefTicks?: number };
    if (w.__mirefTicks !== undefined) return;
    w.__mirefTicks = 0;
    const app = window.__miref!.viewer!.app as unknown as { tick(now: number): unknown };
    const tick = app.tick.bind(app);
    app.tick = (now: number) => { w.__mirefTicks!++; return tick(now); };
  });
  return () => page.evaluate(() => (window as unknown as { __mirefTicks: number }).__mirefTicks);
}

/** Waits until the core has run `n` more maintenance ticks (the condition a "still … after a tick" check needs). */
export async function waitTicks(page: Page, n = 1): Promise<void> {
  const read = await countTicks(page);
  const start = await read();
  await expect.poll(read, { timeout: 5000 + 1500 * n, message: `${n} core tick(s)` }).toBeGreaterThanOrEqual(start + n);
}

/** Animation frames the page has run since the first call (a rAF counter installed once per page). */
export function frameCount(page: Page): Promise<number> {
  return page.evaluate(() => {
    const w = window as unknown as { __mirefFrames?: number };
    if (w.__mirefFrames === undefined) {
      w.__mirefFrames = 0;
      const step = () => { w.__mirefFrames!++; requestAnimationFrame(step); };
      requestAnimationFrame(step);
    }
    return w.__mirefFrames;
  });
}

/**
 * Waits until `read` has returned the same value across at least `minFrames` animation frames (an animation or a
 * camera move has ended: the core moves it every frame). The frame count is read before the value on every poll, so
 * a pass proves those frames ran with the value unchanged; a value that changes restarts the count.
 */
export async function settled<T>(page: Page, read: () => Promise<T>, what = 'value settles', timeout = 10000,
  minFrames = 5): Promise<T> {
  let anchor = { frame: await frameCount(page), value: JSON.stringify(await read()) };
  let value!: T;
  await expect.poll(async () => {
    const frame = await frameCount(page);
    value = await read();
    const now = JSON.stringify(value);
    if (now !== anchor.value) anchor = { frame, value: now };
    return frame - anchor.frame;
  }, { timeout, intervals: [50], message: `${what} (unchanged for ${minFrames} frames)` }).toBeGreaterThanOrEqual(minFrames);
  return value;
}

/** Waits for two animation frames: everything the last input queued for the next frame has been handled and drawn. */
export function frames(page: Page, n = 2): Promise<void> {
  return page.evaluate((k) => new Promise<void>((done) => {
    const step = (left: number) => (left ? requestAnimationFrame(() => step(left - 1)) : done());
    step(k);
  }), n);
}

type Fixtures = { host: Host; keeper: Keeper };
type WorkerFixtures = { relay: Relay };

export const test = base.extend<Fixtures, WorkerFixtures>({
  relay: [async ({}, use, workerInfo) => {
    const relay = new Relay(RELAY_BASE_PORT + workerInfo.parallelIndex);
    if (configured) await relay.start();
    await use(relay);
    await relay.dispose();
  }, { scope: 'worker' }],
  host: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url });
    await use(host);
    await host.dispose();
  },
  keeper: async ({ relay }, use) => {
    const keeper = new Keeper(relay.url);
    await keeper.start();
    await use(keeper);
    await keeper.dispose();
  },
});

export { expect };

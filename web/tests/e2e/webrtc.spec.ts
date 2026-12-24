// Local-relay WebRTC coverage. Run through scripts/test_web_e2e.sh with the debug wasm.
import type { Browser, BrowserContext, Page } from '@playwright/test';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { blake3Hex, makePng } from './files';
import { Host, WEBRTC_CHROMIUM_ARGS, configured, expect, images, initWebRtc, openLive, test } from './harness';

test.use({ launchOptions: { args: WEBRTC_CHROMIUM_ARGS } });
test.skip(!configured, 'run scripts/test_web_e2e.sh');
test.setTimeout(240000);

const WAIT = 90000;
const env = (enabled: boolean) => ({ MIREF_WEBRTC: enabled ? '1' : '0', MIREF_WEBRTC_STUN: '' });
const rtc = (page: Page) => page.evaluate(() => window.__miref!.viewer!.rtcDiagnostics());

async function open(browser: Browser, host: Host, baseURL: string, name: string, enabled = true): Promise<{ context: BrowserContext; page: Page }> {
  const context = await browser.newContext();
  await initWebRtc(context, enabled, name);
  const page = await context.newPage();
  await openLive(page, host.link, baseURL);
  return { context, page };
}

async function peer(host: Host, name: string): Promise<string> {
  let id = '';
  await expect.poll(async () => {
    id = (await host.state()).peers.find((p: { name: string }) => p.name === name)?.node ?? '';
    return id;
  }, { timeout: WAIT, message: `${name} joined` }).not.toBe('');
  return id;
}

async function path(page: Page, node: string, expected: string): Promise<void> {
  try {
    await expect.poll(async () => (await rtc(page))?.paths[node], { timeout: 25000, message: `selected path to ${node}` }).toBe(expected);
  } catch (error) {
    const diag = await page.evaluate(() => ({ rtc: window.__miref?.viewer?.rtcDiagnostics(), test: window.__rtcE2e,
      enabled: localStorage.getItem('miref.webrtc'), stun: localStorage.getItem('miref.webrtc.stun') }));
    throw new Error(`${String(error)}\nRTC diagnostics: ${JSON.stringify(diag)}`);
  }
}

async function hostPath(host: Host, node: string, expected: string): Promise<void> {
  await expect.poll(async () => (await host.state()).peers.find((p: { node: string }) => p.node === node)?.path,
    { timeout: WAIT, message: 'host selected path' }).toBe(expected);
}

async function addImage(page: Page, data: Buffer, name: string): Promise<void> {
  await page.evaluate(({ b64, name }) => {
    const binary = atob(b64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < bytes.length; i++) bytes[i] = binary.charCodeAt(i);
    const dt = new DataTransfer();
    dt.items.add(new File([bytes], name, { type: 'image/png' }));
    const canvas = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    const r = canvas.getBoundingClientRect();
    for (const type of ['dragenter', 'dragover', 'drop']) {
      canvas.dispatchEvent(new DragEvent(type, { dataTransfer: dt, clientX: r.left + r.width / 2,
        clientY: r.top + r.height / 2, bubbles: true, cancelable: true }));
    }
  }, { b64: data.toString('base64'), name });
}

async function webBlob(page: Page, board: string, hash: string, expected: Buffer): Promise<void> {
  await expect.poll(async () => (await images(page)).some((image) => image.source === hash),
    { timeout: WAIT, message: 'remote image appears on the board' }).toBe(true);
  await page.evaluate(({ board, hash }) => window.__miref!.viewer!.app.requestBlob?.(board, hash), { board, hash });
  await expect.poll(() => page.evaluate(({ board, hash }) => window.__miref!.viewer!.platform.blobs.has(board, hash), { board, hash }),
    { timeout: WAIT, message: 'remote image is stored' }).toBe(true);
  const actual = await page.evaluate(async ({ board, hash }) => {
    const original = await window.__miref!.viewer!.platform.blobs.readOriginal(board, hash);
    const digest = await crypto.subtle.digest('SHA-256', await original.arrayBuffer());
    return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
  }, { board, hash });
  expect(actual).toBe(createHash('sha256').update(expected).digest('hex'));
}

async function hostBlob(host: Host, hash: string): Promise<void> {
  await expect.poll(async () => (await host.cmd(`blob ${hash}`)).have, { timeout: WAIT, message: 'host stores image' }).toBe(true);
  expect((await host.cmd(`blob ${hash}`)).blake3).toBe(hash);
}

async function hostAdd(host: Host, bytes: Buffer): Promise<string> {
  const dir = mkdtempSync(join(tmpdir(), 'miref-rtc-image-'));
  try {
    const file = join(dir, 'fresh.png');
    writeFileSync(file, bytes);
    const reply = await host.cmd(`add-image ${file}`, WAIT);
    expect(reply.asset).toBe(blake3Hex(bytes));
    return reply.asset as string;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function fresh(): Buffer {
  const image = makePng(1000, 800, true);
  expect(image.length).toBeGreaterThan(2 * 1024 * 1024);
  return image;
}

// The image always arrives (webBlob); whether it went directly depends on the direct path staying up for the whole
// transfer, and the app rightly falls back to the relay when it does not. A busy machine loses that race now and then.
test.describe('direct between two pages', () => {
  test.describe.configure({ retries: 2 });
  test('Chromium peers transfer fresh images both ways over WebRTC', async ({ browser, relay, baseURL }) => {
    const host = await Host.start({ relay: relay.url, role: 'edit', env: env(false) });
    let a: Awaited<ReturnType<typeof open>> | undefined;
    let b: Awaited<ReturnType<typeof open>> | undefined;
    try {
      a = await open(browser, host, baseURL!, 'Ann');
      b = await open(browser, host, baseURL!, 'Bo');
      const [ann, bo, board] = await Promise.all([peer(host, 'Ann'), peer(host, 'Bo'), host.state().then((s) => s.board as string)]);
      await Promise.all([path(a.page, bo, 'webrtc'), path(b.page, ann, 'webrtc')]);
      await host.stop(); // only the browser-to-browser connection can serve the new images
      for (const [source, dest, to, from] of [[a.page, b.page, bo, ann], [b.page, a.page, ann, bo]] as const) {
        const image = fresh();
        // The owner going away may have moved them to the relay for a moment.
        await Promise.all([path(source, to, 'webrtc'), path(dest, from, 'webrtc')]);
        const before = (await rtc(source))!.sentBytes!;
        const recvBefore = (await rtc(dest))!.recvBytes!;
        await addImage(source, image, 'fresh.png');
        await webBlob(dest, board, blake3Hex(image), image);
        expect((await rtc(source))!.sentBytes! - before).toBeGreaterThan(image.length * 0.8);
        expect((await rtc(dest))!.recvBytes! - recvBefore).toBeGreaterThan(image.length * 0.8);
      }
    } finally {
      await a?.context.close(); await b?.context.close(); await host.dispose();
    }
  });
});

test('Chromium and miref-host transfer fresh images both ways over WebRTC', async ({ browser, relay, baseURL }) => {
  const host = await Host.start({ relay: relay.url, role: 'edit', env: env(true) });
  let web: Awaited<ReturnType<typeof open>> | undefined;
  try {
    web = await open(browser, host, baseURL!, 'Ann');
    const [ann, state] = await Promise.all([peer(host, 'Ann'), host.state()]);
    await Promise.all([path(web.page, state.node, 'webrtc'), hostPath(host, ann, 'webrtc')]);
    const fromWeb = fresh();
    const sentBefore = (await rtc(web.page))!.sentBytes!;
    const recvBefore = (await host.state()).webrtc.recvBytes as number;
    await addImage(web.page, fromWeb, 'web.png');
    await hostBlob(host, blake3Hex(fromWeb));
    expect((await rtc(web.page))!.sentBytes! - sentBefore).toBeGreaterThan(fromWeb.length * 0.8);
    expect((await host.state()).webrtc.recvBytes - recvBefore).toBeGreaterThan(fromWeb.length * 0.8);
    const fromHost = fresh();
    const hostSentBefore = (await host.state()).webrtc.sentBytes as number;
    const webRecvBefore = (await rtc(web.page))!.recvBytes!;
    const hash = await hostAdd(host, fromHost);
    await webBlob(web.page, state.board, hash, fromHost);
    expect((await host.state()).webrtc.sentBytes - hostSentBefore).toBeGreaterThan(fromHost.length * 0.8);
    expect((await rtc(web.page))!.recvBytes! - webRecvBefore).toBeGreaterThan(fromHost.length * 0.8);
  } finally {
    await web?.context.close(); await host.dispose();
  }
});

test('channel death mid-image falls back to the relay and edits converge', async ({ browser, relay, baseURL }) => {
  const host = await Host.start({ relay: relay.url, role: 'edit', env: env(true) });
  let web: Awaited<ReturnType<typeof open>> | undefined;
  try {
    web = await open(browser, host, baseURL!, 'Ann');
    const [ann, state] = await Promise.all([peer(host, 'Ann'), host.state()]);
    await Promise.all([path(web.page, state.node, 'webrtc'), hostPath(host, ann, 'webrtc')]);
    const image = fresh();
    await web.page.evaluate(() => window.__rtcE2e!.armClose(256 * 1024));
    await addImage(web.page, image, 'interrupted.png');
    await expect.poll(() => web!.page.evaluate(() => window.__rtcE2e!.closed), { timeout: WAIT }).toBe(true);
    const sent = await web.page.evaluate(() => window.__rtcE2e!.sent);
    expect(sent).toBeLessThan(image.length * 0.8);
    await Promise.all([path(web.page, state.node, 'relay'), hostPath(host, ann, 'relay'), hostBlob(host, blake3Hex(image))]);
    const other = fresh();
    const otherHash = await hostAdd(host, other);
    await webBlob(web.page, state.board, otherHash, other);
    expect((await host.state()).items.some((item: { asset: string }) => item.asset === blake3Hex(image))).toBe(true);
  } finally {
    await web?.context.close(); await host.dispose();
  }
});

test('flag off keeps the peer on the relay and starts no WebRTC negotiation', async ({ browser, relay, baseURL }) => {
  const host = await Host.start({ relay: relay.url, role: 'edit', env: env(true) });
  let web: Awaited<ReturnType<typeof open>> | undefined;
  try {
    web = await open(browser, host, baseURL!, 'Ann', false);
    const [ann, state] = await Promise.all([peer(host, 'Ann'), host.state()]);
    await Promise.all([path(web.page, state.node, 'relay'), hostPath(host, ann, 'relay')]);
    expect((await rtc(web.page))!.statsAvailable).toBe(false);
    expect(await web.page.evaluate(() => window.__rtcE2e!.connections)).toBe(0);
    expect((await host.state()).webrtc.sentBytes).toBe(0);
  } finally {
    await web?.context.close(); await host.dispose();
  }
});

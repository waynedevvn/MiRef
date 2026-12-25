import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { createServer, type ViteDevServer } from 'vite';
import { chromium, type Browser, type Page } from '@playwright/test';

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, '../../..');
const fixturesDir = path.resolve(here, '../../fixtures/panels');

/** The 16 editor snapshots from `cargo run -p ref-core --example dump_panels`. */
const EDITOR_FIXTURES = fs
  .readdirSync(fixturesDir)
  .filter((f) => f.startsWith('editor-') && f.endsWith('.json'))
  .map((f) => f.slice(0, -'.json'.length))
  .sort();

interface Node { id: string; widget: Record<string, unknown> & { type: string }; children: Node[] }
interface Call { kind: 'ui' | 'uiKey'; panel: string; id: string; value?: unknown; key?: string; mods?: number; text?: string }

function load(name: string): Node {
  return JSON.parse(fs.readFileSync(path.join(fixturesDir, `${name}.json`), 'utf8'));
}

/** Panel name of a fixture file: `editor-selection-note` -> `selection`. */
function panelOf(name: string): string {
  return name.replace(/^editor-/, '').split('-')[0];
}

/** Open every popover (the core decides that; the fixtures were dumped closed) so their contents render. */
function openPopovers(n: Node): Node {
  const widget = { ...n.widget };
  if (widget.type === 'popover') widget.open = true;
  return { ...n, widget, children: n.children.map(openPopovers) };
}

function find(n: Node, id: string): Node | null {
  if (n.id === id) return n;
  for (const c of n.children) {
    const hit = find(c, id);
    if (hit) return hit;
  }
  return null;
}

function leaf(id: string, widget: Record<string, unknown>, children: Node[] = []): Node {
  return { id, widget: widget as Node['widget'], children };
}

const settingsPages = {
  general: ['updates', 'windows', 'storage'],
  look: ['colours'],
  canvas: ['behaviour', 'view-tools'],
  images: ['groups', 'editing', 'display'],
  account: ['backup'],
};

function settingsTree(tab: keyof typeof settingsPages, subPage?: string): Node {
  const action = (id: string, label: string, icon: string) =>
    leaf(id, { type: 'actionButton', kind: 'ghost', label, icon });
  const names: Record<string, string> = { look: 'Look', colours: 'Colours' };
  const rows = subPage
    ? Array.from({ length: subPage === 'colours' ? 17 : 3 }, (_, i) =>
      leaf(`setting:example${i}`, { type: 'toggle', label: `Option ${i}`, value: false }))
    : settingsPages[tab].map((name) => action(`settings:page:${name}`, names[name] ?? name, 'chevron-right.svg'));
  return leaf('settings', { type: 'dialog', title: subPage ? names[subPage] ?? subPage : 'Settings' }, [
    ...(subPage ? [action('settings:back', names[tab] ?? tab, 'chevron-left.svg')] : []),
    leaf('settings:nav', {
      type: 'tabs', style: 'sidebar', value: tab,
      options: Object.keys(settingsPages).map((value) => ({ value, label: names[value] ?? value })),
    }),
    leaf(`settings:content:${subPage ?? tab}`, { type: 'stack', gap: 8 }, rows),
  ]);
}

function shareWithPeople(count: number, wrapLast = false): Node {
  const rows = Array.from({ length: count }, (_, index) => {
    const id = `share:member:${index}`;
    const role = index === 0
      ? leaf(`${id}:role`, { type: 'text', text: 'Owner', tone: 'muted' })
      : leaf(`${id}:role`, { type: 'select', label: '', value: 'editor', options: [
        { value: 'editor', label: 'Can edit' }, { value: 'viewer', label: 'Can view' },
      ] });
    const row = leaf(id, { type: 'row', gap: 10 }, [
      leaf(`${id}:info`, { type: 'stack', gap: 1 }, [
        leaf(`${id}:name`, { type: 'text', text: `Person ${index + 1}`, tone: 'normal' }),
      ]),
      role,
    ]);
    return wrapLast && index === count - 1 ? leaf(`${id}:wrap`, { type: 'stack', gap: 4 }, [row]) : row;
  });
  return leaf('share', { type: 'dialog', title: 'Share' }, [
    leaf('share:invite-email', {
      type: 'field', label: 'Email address', value: '', placeholder: '', maxLen: 254, error: '', disabled: false,
    }),
    leaf('share:people-section', { type: 'stack', gap: 6 }, [
      leaf('share:people-head', { type: 'text', text: 'People with access', tone: 'muted' }),
      leaf('share:people', { type: 'stack', gap: 0 }, rows),
    ]),
    leaf('share:link-band', { type: 'text', text: 'Link access', tone: 'muted' }),
    leaf('share:foot', { type: 'row', gap: 8 }, [
      leaf('share:done', { type: 'actionButton', label: 'Done', kind: 'surface', disabled: false }),
    ]),
  ]);
}

describe('edit panel widgets (E10)', { timeout: 20000 }, () => {
  let server: ViteDevServer;
  let browser: Browser;
  let page: Page;

  const mount = (panels: Record<string, Node>, opts: { touch?: boolean; handledKeys?: string[] } = {}) =>
    page.evaluate(([p, o]) => (window as any).__widgets.mount(p, o), [panels, opts] as const);
  const update = (panels: Record<string, Node>) =>
    page.evaluate((trees) => (window as any).__widgets.update(trees), panels);
  const calls = (): Promise<Call[]> => page.evaluate(() => (window as any).__widgets.calls());
  const uiCalls = async () => (await calls()).filter((c) => c.kind === 'ui').map(({ panel, id, value }) => ({ panel, id, value }));

  beforeAll(async () => {
    server = await createServer({
      root: webRoot,
      configFile: path.join(webRoot, 'vite.config.ts'),
      server: { port: 0, strictPort: false, host: '127.0.0.1' },
      logLevel: 'silent',
    });
    await server.listen();
    const addr = server.httpServer?.address();
    if (!addr || typeof addr === 'string') throw new Error('failed to start vite dev server');
    browser = await chromium.launch({ headless: true });
    page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(4000);
    await page.goto(`http://127.0.0.1:${addr.port}/tests/ui/widgets/harness.html`, {
      waitUntil: 'domcontentloaded',
      timeout: 20_000,
    });
    await page.waitForFunction(() => '__widgets' in window, undefined, { timeout: 5_000 });
  }, 30000);

  afterAll(async () => {
    await browser?.close();
    await server?.close();
  });

  beforeEach(async () => {
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  });

  it('has all 16 editor fixtures', () => {
    expect(EDITOR_FIXTURES.length).toBe(16);
  });

  it('keeps Settings bounds, header and rail fixed across every page and clamps on resize', async () => {
    await mount({ settings: settingsTree('general') });
    const frame = page.getByRole('dialog');
    const header = frame.locator('.miref-dialog-head');
    const rail = frame.getByRole('tablist');
    const originalRail = await rail.elementHandle();
    const expected = await frame.boundingBox();
    const expectedHeader = await header.boundingBox();
    const expectedRail = await rail.boundingBox();
    const content = frame.locator('.miref-settings-pane > .miref-stack');
    const contentWidth = await content.evaluate((pane) => pane.clientWidth);
    expect(expected).toMatchObject({ width: 760, height: 560 });
    for (const tab of Object.keys(settingsPages) as (keyof typeof settingsPages)[]) {
      for (const subPage of [undefined, ...settingsPages[tab]]) {
        await update({ settings: settingsTree(tab, subPage) });
        expect(await frame.boundingBox()).toEqual(expected);
        expect(await header.boundingBox()).toEqual(expectedHeader);
        expect(await rail.boundingBox()).toEqual(expectedRail);
        expect(await content.evaluate((pane) => pane.clientWidth)).toBe(contentWidth);
      }
    }
    expect(await rail.evaluate((current, original) => current === original, originalRail)).toBe(true);
    await originalRail?.dispose();
    try {
      await page.setViewportSize({ width: 700, height: 480 });
      expect(await frame.boundingBox()).toMatchObject({ width: 652, height: 432 });
      await update({ settings: settingsTree('look', 'colours') });
      expect(await frame.boundingBox()).toMatchObject({ width: 652, height: 432 });
      expect(await frame.locator('.miref-settings-pane').evaluate((pane) => pane.scrollHeight > pane.clientHeight)).toBe(true);
      await page.setViewportSize({ width: 390, height: 580 });
      expect(await frame.boundingBox()).toMatchObject({ width: 390, height: 580 });
      expect(await rail.evaluate((tabs) => getComputedStyle(tabs).flexDirection)).toBe('row');
    } finally {
      await page.setViewportSize({ width: 1280, height: 900 });
    }
  });

  it('keeps other dynamic dialog frames fixed when their content changes', async () => {
    for (const [id, width, height] of [
      ['share', 560, 660], ['exportImages', 460, 420], ['exportScene', 460, 420],
      ['shortcuts', 940, 640], ['versions', 940, 640], ['import-media', 492, 600],
      ['manageImages', 460, 620], ['library', 808, 680],
    ] as const) {
      const dialog = (children: Node[]) => leaf(id, { type: 'dialog', title: id }, children);
      await mount({ [id]: dialog([leaf('first', { type: 'text', text: 'Sign in' })]) });
      const frame = page.getByRole('dialog');
      const expected = await frame.boundingBox();
      expect(expected, id).toMatchObject({ width, height });
      await update({ [id]: dialog(Array.from({ length: 50 }, (_, i) =>
        leaf(`item:${i}`, { type: 'text', text: `Item ${i}` }))) });
      expect(await frame.boundingBox(), id).toEqual(expected);
    }
  });

  it('keeps every line of the join card in place from one state to the next', async () => {
    const text = (id: string, value: string, tone = 'normal') => leaf(id, { type: 'text', text: value, tone });
    const button = (id: string, label: string, kind: string) => leaf(id, { type: 'actionButton', label, icon: null, shortcut: null, kind, disabled: false });
    const card = (state: string, heading: string, line: Node, field: Node[], actions: Node[], account = true) => ({
      share: leaf('share', { type: 'dialog', title: 'Joining shared board' }, [
        leaf('share:wait-card', { type: 'stack', gap: 0 }, [
          leaf('share:mark', { type: 'boardMark', state }), text('share:waiting', heading), line, ...field,
          leaf('share:actions', { type: 'row', gap: 8 }, actions),
        ]),
        ...(account ? [leaf('share:account', { type: 'row', gap: 11 }, [
          leaf('share:account:avatar', { type: 'avatar', initials: 'W', peerIndex: 4, medium: true, online: null }),
          text('share:account:email', 'wayne@example.com', 'muted'), button('share:sign-out', 'Đăng xuất', 'ghost'),
        ])] : []),
      ]),
    });
    const detail = (value: string) => text('share:waiting-detail', value, 'muted');
    const password = [leaf('share:password:input', { type: 'field', label: '', value: '', placeholder: 'Mật khẩu', maxLen: 128, error: '', disabled: false })];
    const open = [button('share:password:submit', 'Mở bảng', 'gold')];
    const states: [string, Record<string, Node>][] = [
      ['opening', card('opening', 'Đang mở bảng…', detail('Đang kết nối…'), [leaf('share:progress', { type: 'progress', percent: null })], [button('share:cancel-request', 'Hủy', 'ghost')])],
      ['waiting', card('waiting', 'Đang chờ phê duyệt', detail('Bảng sẽ mở khi bạn được cho vào.'), [], [button('share:cancel-request', 'Hủy yêu cầu', 'ghost'), button('share:keep-waiting', 'Chờ ở nền', 'gold')])],
      ['problem', card('problem', 'Không thể kết nối', detail(''), [], [])],
      ['ended', card('ended', 'Yêu cầu bị từ chối', detail('Hãy nhắn chủ bảng nếu bạn cần vào.'), [], [], false)],
      ['password', card('locked', 'Nhập mật khẩu', detail('Hỏi người đã gửi liên kết cho bạn.'), password, open, false)],
      ['wrong', card('locked', 'Nhập mật khẩu', text('share:password:error', 'Sai mật khẩu. Hãy thử lại.', 'error'), password, open, false)],
    ];
    const seen: Record<string, number[]> = {};
    await mount(states[0][1]);
    for (const [name, tree] of states) {
      await update(tree);
      if (process.env.JOIN_CARD_SHOTS) await page.screenshot({ path: `${process.env.JOIN_CARD_SHOTS}/w-${name}.png`, clip: { x: 430, y: 270, width: 420, height: 360 } });
      seen[name] = await page.evaluate(() => {
        const at = (q: string) => Math.round(document.querySelector(q)!.getBoundingClientRect().top);
        const line = document.querySelector('[data-node-id="share:waiting"]')!.nextElementSibling!;
        return [at('.miref-dialog'), at('[data-node-id="share:mark"]'), at('[data-node-id="share:waiting"]'), Math.round(line.getBoundingClientRect().top), Math.round(line.getBoundingClientRect().height), at('[data-node-id="share:actions"]')];
      });
    }
    expect(seen.opening[0]).toBe(900 / 2 - 148);
    await update(states[0][1]);
    expect(await page.locator('[data-node-id="share:progress"]').boundingBox()).toMatchObject({ width: 168, height: 3 });
    await update({ loading: leaf('toasts:loading', { type: 'island', solid: true, gap: 8 }, [
      text('toasts:loading:label', 'Đang tải ảnh', 'muted'), text('toasts:loading:count', '14/32'), text('toasts:loading:percent', '44%'),
      leaf('toasts:loading:bar', { type: 'progress', percent: 44 }),
    ]) });
    const pill = (await page.locator('[data-node-id="toasts:loading"]').boundingBox())!, bar = (await page.locator('[data-node-id="toasts:loading:bar"]').boundingBox())!;
    expect([pill.height, Math.round(bar.x - pill.x), Math.round(pill.x + pill.width - bar.x - bar.width), Math.round(pill.y + pill.height - bar.y - bar.height)]).toEqual([46, 15, 15, 10]);
    await update(states.at(-1)![1]);
    const centre = (q: string) => page.locator(q).first().evaluate((e) => { const r = e.getBoundingClientRect(); return Math.round(r.left + r.width / 2); });
    expect(await centre('[data-node-id="share:mark"]')).toBe(await centre('.miref-dialog'));
    for (const name of ['waiting', 'problem', 'ended']) expect(seen[name], name).toEqual(seen.opening);
    expect(seen.wrong).toEqual(seen.password);
    expect(seen.password.slice(0, 5)).toEqual(seen.opening.slice(0, 5));
  });

  it('lists shared boards with their actions inside the page, also on a phone', async () => {
    const text = (id: string, value: string, tone = 'normal') => leaf(id, { type: 'text', text: value, tone });
    const button = (id: string, label: string, kind: string) => leaf(id, { type: 'actionButton', label, icon: null, shortcut: null, kind, disabled: false });
    const row = (key: string, name: Node, note: string, action: Node) => leaf(`library:shared:row:${key}`, { type: 'row', gap: 12 }, [
      leaf(`library:shared:row:${key}:copy`, { type: 'stack', gap: 2 }, [name, text(`library:shared:row:${key}:note`, note, 'muted')]),
      leaf(`library:shared:row:${key}:actions`, { type: 'row', gap: 8 }, [action]),
    ]);
    const long = 'Bảng tham khảo phong cách cho chiến dịch Tết Nguyên Đán năm sau';
    await mount({ share: leaf('share', { type: 'dialog', title: 'Bảng được chia sẻ' }, [
      leaf('library:shared:waiting', { type: 'group', title: 'Đang chờ phê duyệt' }, [
        row('waiting:a', button('library:shared:continue:a', 'Bảng được chia sẻ', 'ghost'), 'Đã xin hôm nay, 14:05', button('library:shared:cancel:a', 'Hủy yêu cầu', 'surface')),
      ]),
      leaf('library:shared:with-me', { type: 'group', title: 'Được chia sẻ với bạn' }, [
        row('with-me:b', text('library:shared:row:with-me:b:name', 'UI Slot Neon'), 'Từ An N., bạn được sửa', button('library:shared:open:b', 'Mở', 'surface')),
        row('with-me:c', text('library:shared:row:with-me:c:name', long), 'Từ Minh T., chỉ xem', button('library:shared:open:c', 'Mở', 'surface')),
      ]),
      leaf('share:foot-divider', { type: 'divider' }),
      leaf('share:foot', { type: 'row', gap: 12 }, [text('share:account:email', 'wayne@example.com', 'muted'), button('share:sign-out', 'Đăng xuất', 'ghost')]),
    ]) });
    try {
      for (const width of [1280, 375]) {
        await page.setViewportSize({ width, height: 812 });
        if (process.env.JOIN_CARD_SHOTS) await page.screenshot({ path: `${process.env.JOIN_CARD_SHOTS}/list-${width}.png` });
        const dialog = (await page.getByRole('dialog').boundingBox())!;
        const actions = await page.locator('[data-node-id^="library:shared:row:"][data-node-id$=":actions"]').all();
        expect(actions).toHaveLength(3);
        const rights = await Promise.all(actions.map(async (a) => { const b = (await a.boundingBox())!; return Math.round(b.x + b.width); }));
        expect(new Set(rights).size, 'one right edge').toBe(1);
        expect(rights[0]).toBeLessThan(dialog.x + dialog.width);
      }
      await page.getByRole('button', { name: 'Mở' }).first().click();
      expect(await calls()).toContainEqual(expect.objectContaining({ kind: 'ui', panel: 'share', id: 'library:shared:open:b' }));
    } finally {
      await page.setViewportSize({ width: 1280, height: 900 });
    }
  });

  it('opens Settings sub-pages from the full row and emits back by click or Escape', async () => {
    await mount({ settings: settingsTree('look') });
    const link = page.getByRole('button', { name: 'Colours' });
    const { width, height } = (await link.boundingBox())!;
    await link.click({ position: { x: width / 2, y: height / 2 } });
    await update({ settings: settingsTree('look', 'colours') });
    expect(await page.getByRole('dialog').getByRole('heading').textContent()).toBe('Colours');
    await page.getByRole('button', { name: 'Look' }).click();
    await update({ settings: settingsTree('look') });
    await link.click();
    await update({ settings: settingsTree('look', 'colours') });
    await page.keyboard.press('Escape');
    await update({ settings: settingsTree('look') });
    expect(await page.getByRole('dialog').getByRole('heading').textContent()).toBe('Settings');
    expect(await uiCalls()).toEqual(['page:colours', 'back', 'page:colours', 'back'].map((id) => ({
      panel: 'settings', id: `settings:${id}`, value: null,
    })));
  });

  for (const touch of [false, true]) {
    it(`renders every editor fixture with no unknown-widget warning (touch: ${touch})`, async () => {
      for (const name of EDITOR_FIXTURES) {
        const tree = openPopovers(load(name));
        await mount({ [panelOf(name)]: tree }, { touch });
        const res = await page.evaluate((panel) => ({
          warnings: (window as any).__widgets.warnings() as string[],
          nodes: document.querySelectorAll(`[data-panel="${panel}"] [data-node-id]`).length,
        }), panelOf(name));
        expect(res.warnings, name).toEqual([]);
        expect(res.nodes, name).toBeGreaterThan(0);
      }
    });
  }

  it('Toggle sends the flipped boolean', async () => {
    const settings = load('editor-settings');
    await mount({ settings });
    await page.click('[data-node-id="setting:snap"]');
    await page.click('[data-node-id="setting:smartGuides"]');
    expect(await uiCalls()).toEqual([
      { panel: 'settings', id: 'setting:snap', value: true },
      { panel: 'settings', id: 'setting:smartGuides', value: false },
    ]);
    expect(await page.getAttribute('[data-node-id="setting:smartGuides"]', 'aria-checked')).toBe('true');
  });

  it('Slider commits once after a captured pointer drag and after a keyboard change', async () => {
    const id = 'sel:adjust:exposure';
    await mount({ selection: leaf(id, { type: 'slider', label: 'Exposure', min: -1, max: 1, value: 0, display: '', disabled: false }) });
    const control = page.locator(`[data-node-id="${id}"] .miref-slider-control`);
    const { x, y, width, height } = (await control.boundingBox())!;
    await page.mouse.move(x + width * 0.6, y + height / 2);
    await page.mouse.down();
    await page.mouse.move(x + width + 20, y + height / 2);
    expect((await uiCalls()).map((c) => c.value)).toEqual([expect.any(Number), 1]);
    await page.mouse.up();
    await control.getByRole('slider', { name: 'Exposure' }).press('ArrowRight');
    expect(await uiCalls()).toEqual([
      { panel: 'selection', id, value: expect.any(Number) },
      { panel: 'selection', id, value: 1 },
      { panel: 'selection', id, value: null },
      { panel: 'selection', id, value: 0.02 },
      { panel: 'selection', id, value: null },
    ]);
  });

  it('Adjust histogram sends each named handle position then one release', async () => {
    const id = 'sel:adjust:histogram';
    const data = {
      bars: Array.from({ length: 256 }, (_, i) => Math.round(i / 2.55)),
      levels_black: 0.2, levels_mid: 0.5, levels_white: 0.8,
      labels: ['Black point', 'Midpoint', 'White point'],
    };
    await mount({ selection: leaf(id, { type: 'custom', kind: 'adjust-histogram', data: JSON.stringify(data) }) });
    const plot = page.locator(`[data-node-id="${id}"] .plot`);
    expect(await plot.locator('span').count()).toBe(256);
    const plotWidth = (await plot.boundingBox())!.width;
    const keys = ['levels_black', 'levels_mid', 'levels_white'] as const;
    for (const label of data.labels) {
      const { x, y, width, height } = (await page.getByRole('slider', { name: label }).boundingBox())!;
      await page.mouse.move(x + width / 2, y + height / 2);
      await page.mouse.down();
      await page.mouse.move(x + width / 2 + plotWidth * 0.1, y + height / 2 + 80);
      await page.mouse.up();
    }
    const emitted = await uiCalls();
    expect(emitted).toHaveLength(6);
    keys.forEach((key, i) => {
      const handle = `${id}:${key}`;
      expect(emitted[i * 2]).toMatchObject({ panel: 'selection', id: handle });
      expect(emitted[i * 2].value).toBeCloseTo(data[key] + 0.1, 2);
      expect(emitted[i * 2 + 1]).toEqual({ panel: 'selection', id: handle, value: null });
    });
  });

  it('Adjust histogram handle hit areas are at least 24 px on both axes', async () => {
    const id = 'sel:adjust:histogram';
    const data = {
      bars: Array.from({ length: 256 }, () => 50),
      levels_black: 0.2, levels_mid: 0.5, levels_white: 0.8,
      labels: ['Black point', 'Midpoint', 'White point'],
    };
    await mount({ selection: leaf(id, { type: 'custom', kind: 'adjust-histogram', data: JSON.stringify(data) }) });
    for (const label of data.labels) {
      const box = (await page.getByRole('slider', { name: label }).boundingBox())!;
      expect(box.width).toBeGreaterThanOrEqual(24);
      expect(box.height).toBeGreaterThanOrEqual(24);
    }
  });

  it('Adjust histogram resets its range DOM value when a nudge clamps at the guard', async () => {
    const id = 'sel:adjust:histogram';
    const data = {
      bars: Array.from({ length: 256 }, () => 50),
      levels_black: 0.79, levels_mid: 0.795, levels_white: 0.8,
      labels: ['Black point', 'Midpoint', 'White point'],
    };
    await mount({ selection: leaf(id, { type: 'custom', kind: 'adjust-histogram', data: JSON.stringify(data) }) });
    const black = page.getByRole('slider', { name: 'Black point' });
    await black.focus();
    await black.press('ArrowRight');
    expect(Number(await black.inputValue())).toBeCloseTo(0.79, 5);
    const first = (await uiCalls()).filter((c) => c.id === `${id}:levels_black`);
    expect(first[0].value).toBeCloseTo(0.79, 5);
    await black.press('ArrowLeft');
    expect(Number(await black.inputValue())).toBeCloseTo(0.78, 5);
    const second = (await uiCalls()).filter((c) => c.id === `${id}:levels_black`).map((c) => c.value);
    expect(second.some((v) => typeof v === 'number' && Math.abs(v - 0.78) < 1e-5)).toBe(true);
  });

  it('Segmented sends the option value on click and on arrow keys, not the current one', async () => {
    const importMedia = load('editor-importMedia-url');
    await mount({ importMedia });
    await page.click('[data-node-id="import-media:url-kind"] [data-option-value="video"]');
    await page.click('[data-node-id="import-media:url-kind"] [data-option-value="gif"]');
    await page.focus('[data-node-id="import-media:url-kind"] [data-option-value="video"]');
    await page.keyboard.press('ArrowLeft');
    expect(await uiCalls()).toEqual([
      { panel: 'importMedia', id: 'import-media:url-kind', value: 'gif' },
      { panel: 'importMedia', id: 'import-media:url-kind', value: 'image' },
    ]);
  });

  it('Segmented fits every pill to the widest label and centres the label', async () => {
    const options = [
      { value: 'rounded', label: 'Rounded' },
      { value: 'square', label: 'Square (PureRef)' },
      { value: 'other', label: 'Other' },
    ];
    await mount({ settings: leaf('setting:windowStyle', {
      type: 'segmented', label: 'Window style', options, value: 'square',
    }) });
    const segments = await page.getByRole('radio').evaluateAll((buttons) => buttons.map((button) => {
      const pill = button.getBoundingClientRect();
      const slot = button.parentElement!.getBoundingClientRect();
      const label = button.firstElementChild!.getBoundingClientRect();
      const css = getComputedStyle(button);
      return {
        width: pill.width,
        contentWidth: label.width + parseFloat(css.paddingLeft) + parseFloat(css.paddingRight),
        slotWidth: slot.width,
        centreOffset: (label.left + label.width / 2) - (pill.left + pill.width / 2),
      };
    }));
    const widest = Math.max(...segments.map((segment) => segment.contentWidth));
    for (const segment of segments) {
      expect(Math.abs(segment.width - widest)).toBeLessThan(1);
      expect(segment.width).toBeCloseTo(segment.slotWidth);
      expect(Math.abs(segment.centreOffset)).toBeLessThan(1);
    }
  });

  it('Select is a custom list (no native select) and sends the chosen value', async () => {
    const settings = load('editor-settings');
    await mount({ settings });
    expect(await page.locator('select').count()).toBe(0);
    await page.click('[data-node-id="setting:language"] .miref-select-trigger');
    await page.click('[data-node-id="setting:language"] [data-option-value="vi"]');
    expect(await page.locator('[data-node-id="setting:language"] [role="listbox"]').count()).toBe(0);
    // Keyboard: open, move down, choose.
    await page.focus('[data-node-id="setting:grid"] .miref-select-trigger');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    const grid = find(settings, 'setting:grid')!.widget as unknown as { options: { value: string }[]; value: string };
    const at = grid.options.findIndex((o) => o.value === grid.value);
    expect(await uiCalls()).toEqual([
      { panel: 'settings', id: 'setting:language', value: 'vi' },
      { panel: 'settings', id: 'setting:grid', value: grid.options[(at + 1) % grid.options.length].value },
    ]);
  });

  it('Colors: swatch ids with and without a spectrum, drag parts, hex and none', async () => {
    const properties = load('editor-properties');
    const selection = load('editor-selection-note');
    const fillNode = find(properties, 'properties:fill')!;
    const textNode = find(selection, 'sel:color:text')!;
    await mount({ properties: fillNode, selection: textNode });
    const fill = fillNode.widget as unknown as { swatches: { value: string }[] };
    await page.click(`[data-node-id="properties:fill"] [data-swatch-value="${fill.swatches[1].value}"]`);
    const text = textNode.widget as unknown as { swatches: { value: string }[] };
    await page.click(`[data-node-id="sel:color:text"] [data-swatch-value="${text.swatches[2].value}"]`);
    // Spectrum square: press top-right corner -> Point(1, 0), then commit on release.
    const sv = (await page.locator('[data-node-id="sel:color:text"] [data-colors-part="sv"]').boundingBox())!;
    await page.mouse.move(sv.x + sv.width - 4, sv.y + 4); // inside the rounded corner
    await page.mouse.down();
    await page.mouse.up();
    const hue = (await page.locator('[data-node-id="sel:color:text"] [data-colors-part="hue"]').boundingBox())!;
    await page.mouse.click(hue.x + hue.width / 2, hue.y + hue.height / 2);
    const g = (await page.locator('[data-node-id="sel:color:text"] [data-colors-part="rgb:1"]').boundingBox())!;
    await page.mouse.click(g.x + 1, g.y + g.height / 2);
    await page.fill('[data-node-id="sel:color:text:hex"]', '#112233');
    await page.press('[data-node-id="sel:color:text:hex"]', 'Enter');
    await page.click('[data-colors-none="sel:color:text"]');
    const got = await uiCalls();
    expect(got[0]).toEqual({ panel: 'properties', id: 'properties:fill', value: fill.swatches[1].value });
    expect(got[1]).toEqual({ panel: 'selection', id: 'sel:color:text:swatch', value: text.swatches[2].value });
    expect(got[2].id).toBe('sel:color:text:sv');
    const [x, y] = got[2].value as [number, number];
    expect(x).toBeGreaterThan(0.95);
    expect(y).toBeLessThan(0.05);
    expect(got[3]).toEqual({ panel: 'selection', id: 'sel:color:text:commit', value: null });
    expect(got[4].id).toBe('sel:color:text:hue');
    expect(Math.abs((got[4].value as number) - 0.5)).toBeLessThan(0.05);
    expect(got[5]).toEqual({ panel: 'selection', id: 'sel:color:text:commit', value: null });
    expect(got[6].id).toBe('sel:color:text:rgb:1');
    expect(got[6].value as number).toBeLessThan(5);
    expect(got[7]).toEqual({ panel: 'selection', id: 'sel:color:text:commit', value: null });
    expect(got.slice(8)).toEqual([
      { panel: 'selection', id: 'sel:color:text:hex', value: '#112233' },
      { panel: 'selection', id: 'sel:color:text:swatch', value: '' },
    ]);
  });

  it('Colors with a label in a list fold behind a colour well', async () => {
    const settings = load('editor-settings');
    const id = 'setting:canvasBackground';
    const sampleRow = leaf(`${id}:sample-row`, { type: 'row', gap: 6 }, [
      find(settings, id)!,
      leaf(`${id}:sample-inline`, { type: 'iconButton', icon: 'tool-eyedropper.svg', tooltip: 'Pick colour' }),
    ]);
    for (const [tree, trigger] of [
      [settings, `[data-colors-well="${id}"]`],
      [sampleRow, `[data-node-id="${id}"] .miref-colors-trigger`],
    ] as const) {
      await mount({ settings: tree });
      const spectrum = page.locator(`[data-node-id="${id}"] [data-colors-part="sv"]`);
      expect(await spectrum.count()).toBe(0);
      await page.click(trigger);
      expect(await spectrum.count()).toBe(1);
      expect(await uiCalls()).toEqual([]);
    }
  });

  it('a compact colour opens its picker and commits a role edit', async () => {
    const id = 'settings:role:primary';
    const role = leaf(id, {
      type: 'colors', compact: true, label: 'Accent', value: '#aabbcc', swatches: [
        { label: 'Blue', value: '#445566' },
      ], clearable: false, hexInput: true, spectrum: null, error: '',
    });
    await mount({ settings: leaf('group:Colours', { type: 'group', title: 'Colours' }, [role]) });
    const row = page.locator(`[data-node-id="${id}"]`);
    const trigger = row.getByRole('button', { name: 'Accent #aabbcc' });
    const hex = row.getByRole('textbox', { name: 'Accent' });
    expect(await row.getByRole('radio').count()).toBe(0);
    expect(await hex.count()).toBe(0);
    const height = (await row.boundingBox())!.height;
    expect(height).toBe(30);
    await trigger.press('Enter');
    await hex.fill('#102030');
    await hex.press('Enter');
    expect(await row.getByRole('radio', { name: 'Blue' }).count()).toBe(1);
    expect((await row.boundingBox())!.height).toBe(height);
    expect(await uiCalls()).toEqual([{ panel: 'settings', id: `${id}:hex`, value: '#102030' }]);
    await hex.press('Escape');
    expect(await hex.count()).toBe(0);
    expect(await trigger.evaluate((el) => el === document.activeElement)).toBe(true);
  });

  it('Card, Dock, Grid and ThumbnailCard send their ids', async () => {
    const importMedia = load('editor-importMedia');
    const dock = load('editor-dock');
    const library = leaf('library:grid', { type: 'grid', minWidth: 160 }, [
      leaf('library:board:a', {
        type: 'thumbnailCard', title: 'Board A', subtitle: '14 items\t2 min ago', badge: 'Live', badgeLive: true,
        previewColor: '#334455', pinned: true, selected: false,
      }),
      leaf('library:board:b', {
        type: 'thumbnailCard', title: 'Board B', subtitle: '', badge: null, badgeLive: false,
        previewColor: 'url(x)', pinned: false, selected: true,
      }),
    ]);
    await mount({ importMedia });
    await page.click('[data-node-id="import-media:files"]');
    const got = await uiCalls();
    await mount({ dock, library });
    await page.click('[data-node-id="dock:hand"]');
    await page.click('[data-node-id="library:board:a"]');
    await page.dblclick('[data-node-id="library:board:b"]');
    got.push(...(await uiCalls()));
    expect(got.slice(0, 3)).toEqual([
      { panel: 'importMedia', id: 'import-media:files', value: null },
      { panel: 'dock', id: 'dock:hand', value: null },
      { panel: 'library', id: 'library:board:a', value: null },
    ]);
    expect(got).toContainEqual({ panel: 'library', id: 'library:board:b', value: { type: 'doubleClick' } });
    const meta = await page.locator('[data-node-id="library:board:a"] .miref-thumb-meta span').allTextContents();
    expect(meta).toEqual(['14 items', '2 min ago']);
    // A colour that is not a hex colour never reaches the style.
    expect(await page.getAttribute('[data-node-id="library:board:b"] .miref-thumb-frame', 'style')).toBeNull();
    const cols = await page.evaluate(() =>
      getComputedStyle(document.querySelector('[data-node-id="library:grid"]')!).gridTemplateColumns.split(' ').length);
    expect(cols).toBe(2);
  });

  it('a dialog sends Enter to uiKey only when the dialog itself has focus, not from its buttons', async () => {
    const btn = leaf('import-choice:cancel', { type: 'button', label: 'Cancel', icon: null, shortcut: null, selected: false, disabled: false, danger: false, swatch: null });
    const tree = leaf('import-choice', { type: 'dialog', title: 'Import A.pur' }, [btn]);
    await mount({ importChoice: tree }, { handledKeys: ['Enter'] });
    await page.locator('[role="dialog"]').evaluate((el) => (el as HTMLElement).focus());
    await page.keyboard.press('Enter');
    await page.focus('[data-node-id="import-choice:cancel"]');
    await page.keyboard.press('Enter');
    const got = (await calls()).map((c) => [c.kind, c.panel, c.id, c.key ?? c.value ?? null]);
    expect(got).toEqual([
      ['uiKey', 'importChoice', 'import-choice', 'Enter'],
      ['ui', 'importChoice', 'import-choice:cancel', null],
    ]);
  });

  it('renders Invite at full opacity with a distinct disabled fill', async () => {
    for (const disabled of [true, false]) {
      const invite = leaf('share:invite', {
        type: 'actionButton', label: 'Invite', kind: 'gold', icon: null, shortcut: null, disabled,
      });
      await mount({ share: leaf('share', { type: 'dialog', title: 'Share' }, [invite]) });
      const button = page.getByRole('button', { name: 'Invite' });
      expect(await button.isDisabled()).toBe(disabled);
      const style = await button.evaluate((element) => {
        const { backgroundColor, color, opacity } = getComputedStyle(element);
        return { backgroundColor, color, opacity };
      });
      expect(style).toEqual(disabled
        ? { backgroundColor: 'rgb(45, 41, 37)', color: 'rgb(246, 241, 233)', opacity: '1' }
        : { backgroundColor: 'rgb(59, 91, 219)', color: 'rgb(255, 255, 255)', opacity: '1' });
    }
  });

  it('centres Only you in a row with the same padding and height as the email field', async () => {
    const email = leaf('share:invite-email', {
      type: 'field', label: '', value: '', placeholder: 'Add email address', maxLen: 254, error: '', disabled: false,
    });
    const people = leaf('share:people', { type: 'stack', gap: 2 }, [
      leaf('share:people:empty', { type: 'text', text: 'Only you', tone: 'muted' }),
    ]);
    await mount({ share: leaf('share', { type: 'dialog', title: 'Share' }, [email, people]) });
    const input = page.getByPlaceholder('Add email address');
    const inputStyle = await input.evaluate((element) => {
      const { height, padding } = getComputedStyle(element);
      return { height, padding };
    });
    const rowStyle = await page.getByText('Only you', { exact: true }).evaluate((element) => {
      const { height, padding, alignItems } = getComputedStyle(element);
      return { height, padding, alignItems };
    });
    expect(rowStyle).toEqual({ ...inputStyle, alignItems: 'center' });
  });

  it('keeps short people lists compact and scrolls long lists only when the dialog runs out of space', async () => {
    const list = page.locator('[data-node-id="share:people"]');
    const heights = () => list.evaluate((el) => ({
      visible: el.clientHeight, content: el.scrollHeight,
      body: el.closest('.miref-dialog-body')!.clientHeight,
    }));
    await mount({ share: shareWithPeople(1) });
    expect(await heights()).toMatchObject({ visible: 48, content: 48 });
    await mount({ share: shareWithPeople(8) });
    expect(await heights()).toMatchObject({ visible: 384, content: 384 });
    await mount({ share: shareWithPeople(15) });
    const tall = await heights();
    expect(tall.visible).toBeGreaterThan(384);
    expect(tall.visible).toBeLessThan(tall.content);
    expect(tall.visible).toBeLessThan(tall.body);
    try {
      await page.setViewportSize({ width: 600, height: 310 });
      const short = await heights();
      expect(short.visible).toBeGreaterThanOrEqual(144);
      expect(short.visible).toBeLessThan(tall.visible);
    } finally {
      await page.setViewportSize({ width: 1280, height: 900 });
    }
  });

  it('aligns a read-only role with an editable role and keeps the last menu usable', async () => {
    await mount({ share: shareWithPeople(2) });
    const rightEdge = (selector: string) => page.locator(selector).evaluate((el) => {
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect().right;
    });
    const owner = await rightEdge('[data-node-id="share:member:0:role"]');
    const editable = await rightEdge('[data-node-id="share:member:1:role"] .miref-select-value');
    expect(Math.abs(owner - editable)).toBeLessThan(1);
    await page.getByRole('combobox', { name: 'Can edit' }).click();
    await page.getByRole('option', { name: 'Can view' }).click();
    expect(await uiCalls()).toEqual([{ panel: 'share', id: 'share:member:1:role', value: 'viewer' }]);
  });

  it('clips people rows to the rounded list and omits the final divider, including for wrapped rows', async () => {
    for (const wrapLast of [false, true]) {
      await mount({ share: shareWithPeople(2, wrapLast) });
      const list = await page.locator('[data-node-id="share:people"]').evaluate((el) => ({
        radius: getComputedStyle(el).borderBottomLeftRadius,
        overflow: getComputedStyle(el).overflow,
        dividers: Array.from(el.children, (row) => getComputedStyle(row).borderBottomWidth),
      }));
      expect(parseFloat(list.radius)).toBeGreaterThan(0);
      expect(list.overflow).toBe('auto');
      expect(list.dividers).toEqual(['1px', '0px']);
    }
  });

  it('Field forwards Enter, Escape, Tab and arrows to uiKey with the draft, and skips its own commit when handled', async () => {
    const field = (id: string) => leaf(id, {
      type: 'field', label: 'Link', value: 'a', placeholder: '', maxLen: 100, error: '', disabled: false,
    });
    const tree = leaf('p', { type: 'stack', gap: 4 }, [field('sel:link'), field('other')]);
    await mount({ selection: tree }, { handledKeys: ['Enter', 'Tab'] });
    const input = '[data-node-id="sel:link"] input';
    await page.fill(input, 'https://x');
    await page.press(input, 'Enter');
    await page.press(input, 'ArrowDown');
    await page.press(input, 'Shift+Tab');
    let got = await calls();
    expect(got.map((c) => [c.kind, c.id, c.key ?? c.value, c.text ?? null, c.mods ?? 0])).toEqual([
      ['uiKey', 'sel:link', 'Enter', 'https://x', 0],
      ['uiKey', 'sel:link', 'ArrowDown', 'https://x', 0],
      ['uiKey', 'sel:link', 'Tab', 'https://x', 1],
    ]);
    // Not handled: Enter falls back to the local commit.
    await page.evaluate(() => (window as any).__widgets.mount({}, {}));
    await mount({ selection: tree }, { handledKeys: [] });
    await page.fill('[data-node-id="other"] input', 'b');
    await page.press('[data-node-id="other"] input', 'Enter');
    got = await calls();
    expect(got.map((c) => [c.kind, c.id, c.key ?? c.value])).toEqual([
      ['uiKey', 'other', 'Enter'],
      ['ui', 'other', 'b'],
    ]);
    // Ordinary letters never go to uiKey.
    await page.press('[data-node-id="other"] input', 'x');
    expect((await calls()).length).toBe(2);
  });

  it('Stepper Enter keeps typed input on hover and picks the keyboard-highlighted preset', async () => {
    await mount({ selection: leaf('sel:font-size', {
      type: 'stepper', label: 'Size', value: '24', canDecrease: true, canIncrease: true,
      options: [{ value: '24', label: '24' }, { value: '48', label: '48' }],
    }) });
    const input = page.getByRole('combobox', { name: 'Size' });
    await input.click();
    await input.fill('23');
    await page.getByRole('option', { name: '48' }).hover();
    await input.press('Enter');
    expect((await uiCalls()).map((call) => call.value)).toEqual(['23']);

    await input.click();
    await input.fill('23');
    await input.press('ArrowUp');
    const preset = page.getByRole('option', { name: '48' });
    expect(await input.getAttribute('aria-activedescendant')).toBe(await preset.getAttribute('id'));
    await page.getByRole('option', { name: '24' }).hover();
    await input.press('Enter');
    expect((await uiCalls()).map((call) => call.value)).toEqual(['23', '48']);
  });

  it('focusUi focuses the node by id and null gives focus back', async () => {
    const properties = load('editor-properties');
    await mount({ properties });
    expect(await page.evaluate(() => (window as any).__widgets.focusUi('properties:width'))).toBe(true);
    expect(await page.evaluate(() => (window as any).__widgets.activeId())).toBe('properties:width');
    expect(await page.evaluate(() => (document.activeElement as HTMLInputElement).selectionEnd)).toBe(3);
    expect(await page.evaluate(() => (window as any).__widgets.focusUi('nope'))).toBe(false);
    expect(await page.evaluate(() => (window as any).__widgets.focusUi(null))).toBe(true);
    expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true);
  });

  it('buttons in the selection bar keep the text-edit focus; elsewhere they take it (review finding 12)', async () => {
    const note = load('editor-selection-note');
    const sinkFocused = () => page.evaluate(() => document.activeElement?.id === 'text-sink');
    const got: string[] = [];
    // The bar itself (popovers closed, as the core dumps it).
    await mount({ selection: note });
    for (const id of ['sel:bold', 'sel:typography:trigger']) {
      await page.focus('#text-sink');
      await page.click(`[data-node-id="${id}"]`);
      expect(await sinkFocused(), id).toBe(true);
    }
    await page.focus('#text-sink');
    await page.click('[data-node-id="sel:font-size"] button >> nth=1');
    expect(await sinkFocused(), 'stepper').toBe(true);
    // Touch: a pointerdown from a finger is cancelled the same way.
    await page.focus('#text-sink');
    const touchPrevented = await page.evaluate(() => {
      const el = document.querySelector('[data-node-id="sel:italic"]')!;
      const ev = new PointerEvent('pointerdown', { pointerType: 'touch', bubbles: true, cancelable: true });
      el.dispatchEvent(ev);
      return ev.defaultPrevented;
    });
    expect(touchPrevented).toBe(true);
    got.push(...(await uiCalls()).map((c) => c.id));
    // Typography popover contents: segmented and a text button.
    const typo = find(note, 'sel:typography:popover')!;
    await mount({ selection: leaf('sel:typo-body', { type: 'stack', gap: 4 }, typo.children) });
    await page.focus('#text-sink');
    await page.click('[data-node-id="sel:strike"]');
    expect(await sinkFocused(), 'button').toBe(true);
    await page.focus('#text-sink');
    await page.click('[data-node-id="sel:typography:align"] [data-option-value="1"]');
    expect(await sinkFocused(), 'segmented').toBe(true);
    got.push(...(await uiCalls()).map((c) => c.id));
    expect(got).toEqual(['sel:bold', 'sel:typography:trigger', 'sel:font-size', 'sel:strike', 'sel:typography:align']);
    // Outside the selection bar a toggle takes focus as usual.
    await mount({ properties: load('editor-properties-multi') });
    await page.focus('#text-sink');
    await page.click('[data-node-id="properties:mode:snap"]');
    expect(await sinkFocused()).toBe(false);
  });

  it('every new widget target is at least 44 px on touch', async () => {
    const measure = () => page.evaluate(() => {
      const sel = [
        '[role="switch"]', '.miref-segmented-opt', '.miref-select-trigger', '.miref-select-opt',
        '.miref-colors-swatch', '.miref-colors-well', '.miref-colors-none', '.miref-colors-hex', '.miref-card',
      ].join(',');
      return [...document.querySelectorAll<HTMLElement>(sel)]
        .map((el) => ({ el, r: el.getBoundingClientRect() }))
        .filter(({ r }) => r.width > 0 && (r.width < 44 || r.height < 44))
        .map(({ el, r }) => `${el.className} ${Math.round(r.width)}x${Math.round(r.height)}`);
    });
    const small: string[] = [];
    await mount({ settings: load('editor-settings') }, { touch: true });
    await page.click('[data-colors-well="setting:canvasBackground"]');
    await page.click('[data-node-id="setting:language"] .miref-select-trigger');
    small.push(...(await measure()));
    await mount({ importMedia: load('editor-importMedia-url') }, { touch: true });
    small.push(...(await measure()));
    await mount({ importMedia: load('editor-importMedia') }, { touch: true });
    small.push(...(await measure()));
    const note = load('editor-selection-note');
    await mount({ selection: find(note, 'sel:color:box')! }, { touch: true });
    small.push(...(await measure()));
    expect(small).toEqual([]);
  });

  it('hides keyboard shortcut chips on touch (owner iPhone test: "Exit focus mode Tab")', async () => {
    const tree = leaf('row', { type: 'row', gap: 4 }, [
      leaf('focus:exit', { type: 'button', label: 'Exit focus mode', icon: null, shortcut: 'Tab', selected: false, disabled: false, danger: false, swatch: null }),
      leaf('act', { type: 'actionButton', label: 'Act', icon: null, shortcut: 'K', kind: 'ghost', disabled: false }),
    ]);
    const kbds = () => page.evaluate(() => document.querySelectorAll('.miref-panels kbd').length);
    await mount({ overlay: tree }, { touch: false });
    expect(await kbds()).toBe(2);
    await mount({ overlay: tree }, { touch: true });
    expect(await kbds()).toBe(0);
  });

  it('toolbar controls share one 32 px row', async () => {
    const lineTrigger = leaf('sel:line:trigger', {
      type: 'strokeButton', label: 'Line style', text: '4 pt', width: 4, length: 40,
      paths: [[[8, 16], [32, 16]]], dots: [], height: 32, color: '#2458d3', arrow: '→', selected: false, disabled: false,
    });
    const swatchTrigger = leaf('sel:color:stroke:trigger', {
      type: 'swatchButton', label: 'Stroke colour', swatch: '#2458d3', selected: false, disabled: false,
    });
    const tree = leaf('selection', { type: 'row', gap: 8 }, [
      leaf('sel:draw-mode', {
        type: 'segmented', label: 'Draw mode', showLabel: false, value: 'pen',
        options: [
          { value: 'pen', label: 'Pen', icon: 'draw-pen.svg' },
          { value: 'sketch', label: 'Sketch', icon: 'draw-sketch.svg' },
          { value: 'highlighter', label: 'Highlighter', icon: 'draw-highlighter.svg' },
        ],
      }),
      leaf('sel:tool-divider-mode', { type: 'divider' }),
      leaf('sel:line:popover', { type: 'popover', trigger: lineTrigger, open: false }, [
        leaf('sel:line:panel', { type: 'stack', gap: 8 }, []),
      ]),
      leaf('sel:color:stroke:popover', { type: 'popover', trigger: swatchTrigger, open: false }, [
        leaf('sel:color:stroke:panel', { type: 'stack', gap: 8 }, []),
      ]),
    ]);
    await mount({ selection: tree });
    const boxes = await page.evaluate(() => {
      const ids = ['sel:draw-mode', 'sel:line:trigger', 'sel:color:stroke:trigger'];
      return ids.map((id) => {
        const r = document.querySelector(`[data-node-id="${id}"]`)!.getBoundingClientRect();
        return { id, height: Math.round(r.height), centre: Math.round(r.top + r.height / 2) };
      });
    });
    expect(boxes.map((b) => [b.id, b.height])).toEqual([
      ['sel:draw-mode', 32], ['sel:line:trigger', 32], ['sel:color:stroke:trigger', 32],
    ]);
    expect(new Set(boxes.map((b) => b.centre)).size, 'controls share one centred line').toBe(1);
    expect(await page.locator('[data-node-id="sel:draw-mode"] [data-option-value="pen"]').getAttribute('aria-label')).toBe('Pen');
  });

  it('renders text-colour and background SwatchButtons distinctly with their tooltips', async () => {
    const textTrig = leaf('sel:color:text:trigger', {
      type: 'swatchButton', label: 'Text color', swatch: '#f6f1e9', style: 'text', selected: false, disabled: false,
    });
    const bgTrig = leaf('sel:color:box:trigger', {
      type: 'swatchButton', label: 'Background', swatch: '#202630', style: 'fill', selected: false, disabled: false,
    });
    await mount({ selection: leaf('selection', { type: 'row', gap: 8 }, [textTrig, bgTrig]) });
    const textBtn = page.locator('[data-node-id="sel:color:text:trigger"]');
    const bgBtn = page.locator('[data-node-id="sel:color:box:trigger"]');
    expect(await textBtn.getAttribute('aria-label')).toBe('Text color');
    expect(await textBtn.locator('.miref-swatch-text-glyph').count()).toBe(1);
    expect(await textBtn.locator('.miref-swatch-text-bar').count()).toBe(1);
    expect(await textBtn.locator('.miref-swatch-btn-chip').count()).toBe(0);
    expect(await bgBtn.getAttribute('aria-label')).toBe('Background');
    expect(await bgBtn.locator('.miref-swatch-btn-chip').count()).toBe(1);
    expect(await bgBtn.locator('.miref-swatch-text-glyph').count()).toBe(0);
  });

  it('the line trigger keeps one width across values and arrow ends', async () => {
    const trigger = (text: string, arrow: string) => leaf('sel:line:trigger', {
      type: 'strokeButton', label: 'Line style', text, width: 4, length: 40,
      paths: [[[8, 16], [32, 16]]], dots: [], height: 32, color: '#2458d3', arrow, selected: false, disabled: false,
    });
    const widthOf = async (text: string, arrow: string) => {
      await mount({ selection: leaf('selection', { type: 'row', gap: 8 }, [trigger(text, arrow)]) });
      return page.evaluate(() => document.querySelector('[data-node-id="sel:line:trigger"]')!.getBoundingClientRect().width);
    };
    const base = await widthOf('1 pt', '\u00a0');
    expect(await widthOf('100 pt', '\u00a0')).toBe(base);
    expect(await widthOf('4 pt', '→')).toBe(base);
    expect(await widthOf('4 pt', '↔')).toBe(base);
  });

  it('the grip reports bar position + pointer delta, resets on double-click and stops canvas presses', async () => {
    const tree = leaf('selection', { type: 'row', gap: 8 }, [
      leaf('sel:bar-grip', { type: 'dragHandle', tooltip: 'Drag to move' }),
    ]);
    await mount({ selection: tree });
    expect(await page.locator('[data-node-id="sel:bar-grip"]').getAttribute('aria-label')).toBe('Drag to move');
    await page.evaluate(() => {
      (window as any).__canvasDown = 0;
      document.body.addEventListener('pointerdown', () => { (window as any).__canvasDown += 1; });
    });
    const slot = (await page.locator('[data-panel="selection"]').boundingBox())!;
    const grip = (await page.locator('[data-node-id="sel:bar-grip"]').boundingBox())!;
    const [gx, gy] = [grip.x + grip.width / 2, grip.y + grip.height / 2];
    await page.mouse.move(gx, gy);
    await page.mouse.down();
    await page.mouse.move(gx + 40, gy + 30);
    await page.mouse.up();
    expect((await uiCalls()).at(-1)).toEqual({
      panel: 'selection', id: 'sel:bar-grip', value: [Math.round(slot.x + 40) - 0, Math.round(slot.y + 30) - 0],
    });
    await page.locator('[data-node-id="sel:bar-grip"]').dblclick();
    expect((await uiCalls()).at(-1)).toEqual({ panel: 'selection', id: 'sel:bar-grip', value: { type: 'doubleClick' } });
    expect(await page.evaluate(() => (window as any).__canvasDown), 'grip presses stop at the bar').toBe(0);
  });

  it('an abandoned grip drag (Escape, lost capture) stops moving the bar', async () => {
    const tree = leaf('selection', { type: 'row', gap: 8 }, [
      leaf('sel:bar-grip', { type: 'dragHandle', tooltip: 'Drag to move' }),
    ]);
    await mount({ selection: tree });
    const grip = (await page.locator('[data-node-id="sel:bar-grip"]').boundingBox())!;
    const [gx, gy] = [grip.x + grip.width / 2, grip.y + grip.height / 2];
    await page.mouse.move(gx, gy);
    await page.mouse.down();
    await page.mouse.move(gx + 20, gy + 10);
    const before = (await uiCalls()).length;
    expect(before).toBeGreaterThan(0);
    await page.keyboard.press('Escape');
    await page.mouse.move(gx + 60, gy + 30);
    expect((await uiCalls()).length, 'Escape ends the drag').toBe(before);
    await page.mouse.up();
    // Capture lost without pointerup: the next move must not drag.
    await page.mouse.down();
    await page.mouse.move(gx + 20, gy + 10);
    const mid = (await uiCalls()).length;
    await page.locator('[data-node-id="sel:bar-grip"]').evaluate((el) => {
      const id = 1;
      if (el.hasPointerCapture(id)) el.releasePointerCapture(id);
    });
    await page.mouse.move(gx + 80, gy + 40);
    expect((await uiCalls()).length, 'lost capture ends the drag').toBe(mid);
    await page.mouse.up();
  });

  it('line rows share one grid: preview, left-aligned name, fixed check column', async () => {
    const row = (
      id: string, label: string, text: string, value: string, width: number, selected: boolean,
    ) => leaf(id, {
      type: 'strokeRow', label, text, value, width, length: 96,
      paths: [[[8, 16], [88, 16]]], dots: [], height: 28, color: '#cc3344', selected, disabled: false,
    });
    const tree = leaf('sel:line:widths', { type: 'stack', gap: 2 }, [
      row('sel:line:width:4', '4 pt', '4 pt', '', 4, true),
      row('sel:line:width:22', '22 pt', '22 pt', '', 12, false),
      row('sel:line:style:solid', 'Solid', 'Solid', '', 3, false),
    ]);
    await mount({ selection: tree });
    const measured = await page.evaluate(() =>
      [...document.querySelectorAll<HTMLElement>('.miref-stroke-row')].map((el) => {
        const cs = getComputedStyle(el);
        return {
          id: el.dataset.nodeId,
          height: Math.round(el.getBoundingClientRect().height),
          padding: cs.paddingLeft,
          text: el.querySelector('.miref-stroke-name')?.textContent ?? '',
          value: el.querySelector('.miref-stroke-value')?.textContent ?? '',
          checked: el.querySelector('.miref-stroke-check .miref-icon') !== null,
          stroke: el.querySelector('polyline')?.getAttribute('stroke'),
          valueAlign: el.querySelector<HTMLElement>('.miref-stroke-value')
            ? getComputedStyle(el.querySelector<HTMLElement>('.miref-stroke-value')!).textAlign
            : '',
        };
      }));
    expect(measured.map((r) => [r.id, r.height, r.padding, r.text, r.value, r.checked, r.stroke])).toEqual([
      ['sel:line:width:4', 28, '8px', '4 pt', '', true, '#cc3344'],
      ['sel:line:width:22', 28, '8px', '22 pt', '', false, '#cc3344'],
      ['sel:line:style:solid', 28, '8px', 'Solid', '', false, '#cc3344'],
    ]);
    const lefts = await page.evaluate(() =>
      [...document.querySelectorAll('.miref-stroke-name')].map((el) => Math.round(el.getBoundingClientRect().left)));
    expect(new Set(lefts).size, 'every label starts at the same x').toBe(1);
  });

  it('line trigger shows the current width and arrow glyph, then reports a click', async () => {
    const trigger = leaf('sel:line:trigger', {
      type: 'strokeButton', label: 'Line style', text: '22 pt', width: 12, length: 40,
      paths: [[[8, 16], [32, 16]]], dots: [], height: 32, color: '#cc3344', arrow: '↔', selected: false, disabled: false,
    });
    const tree = leaf('sel:line:popover', { type: 'popover', trigger, open: false }, [
      leaf('sel:line:panel', { type: 'stack', gap: 8 }, []),
    ]);
    await mount({ selection: tree });
    expect(await page.locator('[data-node-id="sel:line:trigger"]').getAttribute('aria-label')).toBe('Line style');
    expect(await page.locator('[data-node-id="sel:line:trigger"] .miref-stroke-btn-value').textContent()).toBe('22 pt');
    expect(await page.locator('[data-node-id="sel:line:trigger"] .miref-stroke-btn-arrow').textContent()).toBe('↔');
    expect(await page.locator('[data-node-id="sel:line:trigger"] polyline').getAttribute('stroke')).toBe('#cc3344');
    await page.click('[data-node-id="sel:line:trigger"]');
    expect(await uiCalls()).toEqual([{ panel: 'selection', id: 'sel:line:trigger', value: null }]);
  });
});

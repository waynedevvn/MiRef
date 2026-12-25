import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { afterEach, expect, it, vi } from 'vitest';
import { createEffects } from '../../src/app/effects';
import { createEditing } from '../../src/app/edit';

afterEach(() => vi.unstubAllGlobals());

it('offers browser opening for a member invite and skips the guest name', () => {
  const invite = readFileSync(new URL('../../../website/b/boot.js', import.meta.url), 'utf8');
  const elements = new Map<string, EventTarget & { hidden: boolean }>();
  const element = (id: string) => {
    if (!elements.has(id)) elements.set(id, Object.assign(new EventTarget(), { hidden: true, style: {} }));
    return elements.get(id)!;
  };
  const window: { mirefBoot?: { askGuestName: boolean } } = {};
  const document = Object.assign(new EventTarget(), {
    getElementById: element,
    querySelector: (selector: string) => selector === 'main.invite' ? element('main') : {
      content: '/web/dev/',
      getAttribute: (name: string) => ({ 'data-entry': 'entry.js', 'data-build': 'dev' })[name],
    },
  });
  runInNewContext(invite, {
    window, document, navigator: { userAgent: 'Desktop' }, setTimeout: vi.fn(),
    location: { pathname: '/b/board', origin: 'https://test.example', hash: '#t=inviter' },
  });
  document.dispatchEvent(new Event('DOMContentLoaded'));
  expect(element('view').hidden).toBe(false);
  element('view').dispatchEvent(new Event('click'));
  expect(window.mirefBoot?.askGuestName).toBe(false);
  expect(element('name-form').hidden).toBe(true);
});

it('starts at once without a board in the address, and for a board opened from that list', () => {
  const invite = readFileSync(new URL('../../../website/b/boot.js', import.meta.url), 'utf8');
  for (const [pathname, search, hash, starts] of [
    ['/b/', '', '', true], ['/b/board', '?web', '#t=inviter', true], ['/b/board', '', '#t=inviter', false], ['/b/board', '', '', false],
  ] as const) {
    const window: { mirefBoot?: object } = {};
    const element = () => Object.assign(new EventTarget(), { hidden: true, style: {} });
    const document = Object.assign(new EventTarget(), {
      getElementById: element,
      querySelector: (selector: string) => selector === 'main.invite' ? element() : {
        content: '/web/dev/', getAttribute: (name: string) => ({ 'data-entry': 'entry.js', 'data-build': 'dev' })[name],
      },
    });
    runInNewContext(invite, {
      window, document, navigator: { userAgent: 'Desktop' }, setTimeout: vi.fn(),
      location: { pathname, search, hash, origin: 'https://test.example' },
    });
    document.dispatchEvent(new Event('DOMContentLoaded'));
    expect(Boolean(window.mirefBoot), pathname + search + hash).toBe(starts);
  }
});

it('says at once when a link only opens on the network of its owner', () => {
  const invite = readFileSync(new URL('../../../website/b/boot.js', import.meta.url), 'utf8');
  const node = '2a'.repeat(32);
  const relay = `${node}01001868747470733a2f2f72656c61792e746573742e636f6d2f`;
  for (const [ticket, keep, nearby] of [
    [`${node}010100c0a80105c03e`, '', true], [`${node}010100c0a80105c03e`, `&k=${'0'.repeat(32)}`, false], [relay, '', false], [node, '', false],
  ] as const) {
    const elements = new Map<string, EventTarget & { textContent?: string }>();
    const element = (id: string) => {
      if (!elements.has(id)) elements.set(id, Object.assign(new EventTarget(), { hidden: true, style: {} }));
      return elements.get(id)!;
    };
    const document = Object.assign(new EventTarget(), { getElementById: element, querySelector: () => null });
    runInNewContext(invite, {
      window: {}, document, navigator: { userAgent: 'Desktop' }, setTimeout: vi.fn(),
      location: { pathname: '/b/board', search: '', hash: `#t=${ticket}&l=a&s=b${keep}`, origin: 'https://test.example' },
    });
    document.dispatchEvent(new Event('DOMContentLoaded'));
    expect(element('lead').textContent === "It only opens on the owner's network.", ticket + keep).toBe(nearby);
  }
});

function effectHarness(open: () => object | null) {
  const origin = 'https://test.example';
  const window = Object.assign(new EventTarget(), { location: { origin }, open });
  let channel: EventTarget | undefined;
  class Channel extends EventTarget {
    constructor(name: string) {
      super();
      expect(name).toBe('miref-auth');
      channel = this;
    }
    close() {}
  }
  vi.stubGlobal('window', window);
  vi.stubGlobal('document', new EventTarget());
  vi.stubGlobal('BroadcastChannel', Channel);
  const app = { key: vi.fn(), authCallback: vi.fn(() => true), authCancelled: vi.fn() };
  const effects = createEffects({} as HTMLElement, app, vi.fn());
  const start = (url = 'https://accounts.google.com/') => effects.run([{ kind: 'authSignIn', url }]);
  const cancel = () => effects.run([{ kind: 'authCancel' }]);
  const reply = (target: EventTarget, from: string, source?: object, hash = '#state=test&id_token=jwt') => {
    const event = Object.assign(new Event('message'), {
      origin: from, source, data: { kind: 'miref-auth', hash },
    });
    target.dispatchEvent(event);
  };
  return { app, start, cancel, reply, window, origin, channel: () => channel!, destroy: effects.destroy };
}

it.each(['opener message', 'broadcast'])('accepts a same-origin %s only for the active sign-in', (transport) => {
  const popup = {};
  const h = effectHarness(() => popup);
  h.start();
  const target = transport === 'broadcast' ? h.channel() : h.window;
  h.reply(target, 'https://other.example', popup);
  if (target === h.window) h.reply(target, h.origin, {});
  expect(h.app.authCallback).not.toHaveBeenCalled();
  h.reply(target, h.origin, popup);
  h.reply(target, h.origin, popup);
  expect(h.app.authCallback).toHaveBeenCalledExactlyOnceWith('#state=test&id_token=jwt');
  h.destroy();
});

it('reports a blocked popup in the same gesture', () => {
  const h = effectHarness(() => null);
  h.start();
  expect(h.app.authCancelled).toHaveBeenCalledOnce();
  h.destroy();
});

it('cancels an open or COOP-severed popup and accepts a retried sign-in', () => {
  const firstClose = vi.fn(() => { throw new DOMException('COOP severed opener'); });
  const firstPopup = { close: firstClose };
  const secondPopup = { close: vi.fn() };
  let opened = 0;
  const h = effectHarness(() => (++opened === 1 ? firstPopup : secondPopup));

  h.start('https://accounts.google.com/#first');
  h.cancel();
  expect(firstClose).toHaveBeenCalledOnce();

  // Late replies from the dismissed attempt (opener or BroadcastChannel) are ignored.
  h.reply(h.window, h.origin, firstPopup, '#state=first&id_token=old');
  h.reply(h.channel(), h.origin, undefined, '#state=first&id_token=old');
  expect(h.app.authCallback).not.toHaveBeenCalled();

  // Retrying opens a fresh popup and accepts its callback.
  h.start('https://accounts.google.com/#second');
  h.reply(h.window, h.origin, firstPopup, '#state=first&id_token=old');
  h.reply(h.channel(), h.origin, undefined, '#state=second&id_token=new');
  expect(h.app.authCallback).toHaveBeenCalledExactlyOnceWith('#state=second&id_token=new');
  h.destroy();
});

it('flushes and warns about pending comments when the canvas is read-only', () => {
  const window = new EventTarget();
  vi.stubGlobal('window', window);
  const flush = vi.fn();
  const flushFiles = vi.fn();
  const editing = createEditing({
    app: { flush, pending: () => ({ unsent: true, uploads: [] }) },
    platform: { blobs: {}, files: { flush: flushFiles } },
    surface: new EventTarget(),
  } as unknown as Parameters<typeof createEditing>[0]);
  const event = new Event('beforeunload', { cancelable: true });
  Object.defineProperty(event, 'returnValue', { value: undefined, writable: true });
  window.dispatchEvent(event);
  expect(flush).toHaveBeenCalledOnce();
  expect(flushFiles).toHaveBeenCalledOnce();
  expect(event.defaultPrevented).toBe(true);
  editing.destroy();
});

it('retries dirty fileStore writes on beforeunload even when app.pending().unsent is false', () => {
  const window = new EventTarget();
  vi.stubGlobal('window', window);
  const flush = vi.fn();
  const flushFiles = vi.fn();
  const editing = createEditing({
    app: { flush, pending: () => ({ unsent: false, uploads: [] }) },
    platform: { blobs: {}, files: { flush: flushFiles, pendingWrites: 1 } },
    surface: new EventTarget(),
  } as unknown as Parameters<typeof createEditing>[0]);
  const event = new Event('beforeunload', { cancelable: true });
  Object.defineProperty(event, 'returnValue', { value: undefined, writable: true });
  window.dispatchEvent(event);
  expect(flush).not.toHaveBeenCalled();
  expect(flushFiles).toHaveBeenCalledOnce();
  expect(event.defaultPrevented).toBe(false);
  editing.destroy();
});

it('prompts and renames on downloadAs, but skips rename on cancel or plain download', () => {
  vi.stubGlobal('window', new EventTarget());
  const downloads: string[] = [];
  const doc = Object.assign(new EventTarget(), {
    createElement: () => ({ href: '', download: '', rel: '', style: {}, click() { downloads.push(this.download); }, remove() {} }),
    body: { appendChild() {} },
  });
  vi.stubGlobal('document', doc);
  const origCreate = URL.createObjectURL;
  const origRevoke = URL.revokeObjectURL;
  vi.stubGlobal('URL', Object.assign(URL, { createObjectURL: () => 'blob:test', revokeObjectURL: () => {} }));
  const ui = vi.fn();
  const onChange = vi.fn();
  const askName = vi.fn<(prompt: string, value: string) => string | null>();
  const effects = createEffects({} as HTMLElement, { key: vi.fn(), ui }, onChange, undefined, undefined, askName);
  const bytes = new Uint8Array([1, 2, 3]);

  try {
    askName.mockReturnValueOnce(null);
    effects.run([{ kind: 'downloadAs', name: 'Old.mir', bytes, prompt: 'Save As…' }]);
    expect(ui).not.toHaveBeenCalled();
    expect(downloads).toEqual([]);

    effects.run([{ kind: 'download', name: 'Old copy.mir', bytes }]);
    expect(ui).not.toHaveBeenCalled();
    expect(downloads).toEqual(['Old copy.mir']);

    askName.mockReturnValueOnce('Renamed Board');
    effects.run([{ kind: 'downloadAs', name: 'Old.mir', bytes, prompt: 'Save As…' }]);
    expect(askName).toHaveBeenLastCalledWith('Save As…', 'Old.mir');
    expect(downloads).toEqual(['Old copy.mir', 'Renamed Board.mir']);
    expect(ui).toHaveBeenCalledExactlyOnceWith('topBar', 'topbar:title', 'Renamed Board');
    expect(onChange).toHaveBeenCalledOnce();
  } finally {
    URL.createObjectURL = origCreate;
    URL.revokeObjectURL = origRevoke;
    effects.destroy();
  }
});

import { afterEach, expect, it, vi } from 'vitest';
import { createEffects } from '../../src/app/effects';

afterEach(() => vi.unstubAllGlobals());

it.each(['selected', 'cancelled', 'unavailable'] as const)('returns the %s screen sample to the core', async (outcome) => {
  const win = new EventTarget() as EventTarget & { EyeDropper?: new () => { open(): Promise<{ sRGBHex: string }> } };
  if (outcome !== 'unavailable') {
    win.EyeDropper = class {
      open() {
        return outcome === 'selected'
          ? Promise.resolve({ sRGBHex: '#abcdef' })
          : Promise.reject(new DOMException('cancelled', 'AbortError'));
      }
    };
  }
  vi.stubGlobal('window', win);
  vi.stubGlobal('document', new EventTarget());
  const app = { key: vi.fn(), screenColor: vi.fn() };
  const wake = vi.fn();
  const effects = createEffects({} as HTMLElement, app, wake);
  effects.run([{ kind: 'pickScreenColor', request: 42 }]);
  await Promise.resolve();
  expect(app.screenColor).toHaveBeenCalledExactlyOnceWith(42, outcome === 'selected' ? '#abcdef' : null, outcome !== 'unavailable');
  expect(wake).toHaveBeenCalledOnce();
  effects.destroy();
});

import { expect, it, vi } from 'vitest';
import { forwardUiKey } from '../../src/ui/widgets/focus';

it('forwards levels history chords and keeps unhandled range keys native', () => {
  const id = 'sel:adjust:histogram:levels_black';
  const undo = { key: 'z', code: 'KeyZ', ctrlKey: true, preventDefault: vi.fn() };
  const redo = { ...undo, key: 'Z', shiftKey: true, preventDefault: vi.fn() };
  const arrow = { key: 'ArrowRight', code: 'ArrowRight', preventDefault: vi.fn() };
  const uiKey = vi.fn().mockReturnValueOnce(true).mockReturnValueOnce(true).mockReturnValueOnce(false);
  for (const key of [undo, redo, arrow]) {
    forwardUiKey(uiKey, 'selection', id, key as unknown as KeyboardEvent, '', null);
  }
  expect(uiKey.mock.calls).toEqual([
    ['selection', id, 'z', 'KeyZ', 4, ''],
    ['selection', id, 'Z', 'KeyZ', 5, ''],
    ['selection', id, 'ArrowRight', 'ArrowRight', 0, ''],
  ]);
  expect(undo.preventDefault).toHaveBeenCalledOnce();
  expect(redo.preventDefault).toHaveBeenCalledOnce();
  expect(arrow.preventDefault).not.toHaveBeenCalled();
});

it('palette: types live and forwards navigation, F3 and Ctrl+Shift+P with preventDefault', async () => {
  const { fieldIsLive } = await import('../../src/ui/types');
  expect(fieldIsLive('palette:query')).toBe(true);
  const uiKey = vi.fn().mockReturnValue(true);
  const keys = [
    { key: 'ArrowUp', code: 'ArrowUp' },
    { key: 'ArrowDown', code: 'ArrowDown' },
    { key: 'Enter', code: 'Enter' },
    { key: 'Escape', code: 'Escape' },
    { key: 'F3', code: 'F3' },
    { key: 'P', code: 'KeyP', ctrlKey: true, shiftKey: true },
  ].map((k) => ({ ...k, preventDefault: vi.fn() }));
  for (const k of keys) forwardUiKey(uiKey, 'palette', 'palette:query', k as unknown as KeyboardEvent, 'q');
  expect(uiKey).toHaveBeenCalledTimes(6);
  for (const k of keys) expect(k.preventDefault).toHaveBeenCalledOnce();
  const other = { key: 'p', code: 'KeyP', preventDefault: vi.fn() };
  expect(forwardUiKey(uiKey, 'palette', 'palette:query', other as unknown as KeyboardEvent, 'q')).toBe(false);
  expect(uiKey).toHaveBeenCalledTimes(6);
});

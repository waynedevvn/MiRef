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

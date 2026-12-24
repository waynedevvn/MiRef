import { describe, expect, it } from 'vitest';
import { splitShortcutCells } from '../../src/ui/shortcutCells';

describe('splitShortcutCells', () => {
  it('splits modifier glyphs, arrows, letters, and preserves multi-char tokens', () => {
    expect(splitShortcutCells('⌥⇧⌘↑')).toEqual(['⌥', '⇧', '⌘', '↑']);
    expect(splitShortcutCells('⌥⇧⌘↓')).toEqual(['⌥', '⇧', '⌘', '↓']);
    expect(splitShortcutCells('⌘F2')).toEqual(['⌘', 'F2']);
    expect(splitShortcutCells('F2')).toEqual(['F2']);
    expect(splitShortcutCells('⌫')).toEqual(['⌫']);
    expect(splitShortcutCells('Ctrl+Shift+S')).toEqual(['Ctrl', 'Shift', 'S']);
    expect(splitShortcutCells('1:1')).toEqual(['1:1']);
    expect(splitShortcutCells('')).toEqual([]);
  });
});

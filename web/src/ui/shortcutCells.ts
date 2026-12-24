/**
 * Split a display shortcut into key cells:
 * - Multi-char ASCII tokens (`F2`, `Esc`, `Ctrl`, `1:1`) stay in one cell.
 * - Every modifier/arrow/symbol/single letter (`⌥`, `⇧`, `⌘`, `↑`, `S`, `⌫`) gets its own cell sized to its glyph advance.
 */
export function splitShortcutCells(keys: string): string[] {
  const cells: string[] = [];
  const trimmed = keys.trim();
  if (!trimmed) return cells;

  let i = 0;
  while (i < trimmed.length) {
    const ch = trimmed[i];
    if (/\s/.test(ch) || (ch === '+' && trimmed.length > 1)) {
      i += 1;
      continue;
    }
    if (/[A-Za-z0-9]/.test(ch)) {
      let end = i + 1;
      while (end < trimmed.length && /[A-Za-z0-9:]/.test(trimmed[end])) {
        end += 1;
      }
      const token = trimmed.slice(i, end);
      if (token.length > 1) {
        cells.push(token);
        i = end;
      } else {
        cells.push(ch);
        i += 1;
      }
    } else {
      // Handle surrogate pairs cleanly with Array.from for non-BMP glyphs.
      const cp = trimmed.codePointAt(i)!;
      const charStr = String.fromCodePoint(cp);
      cells.push(charStr);
      i += charStr.length;
    }
  }
  return cells;
}

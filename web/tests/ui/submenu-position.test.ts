import { describe, expect, it } from 'vitest';
import { placeSubmenu } from '../../src/ui/submenuPosition';

describe('placeSubmenu', () => {
  const base = {
    parentLeft: 200,
    parentWidth: 242,
    firstItemOffset: 6,
    subWidth: 220,
    subHeight: 160,
    minLeft: 8,
    maxRight: 1272,
    minTop: 8,
    maxBottom: 792,
    gap: 6,
  };

  it('lines the submenu first item up with a hovered row near the top without shifting down', () => {
    const res = placeSubmenu({ ...base, rowTop: 120 });
    expect(res.flipped).toBe(false);
    expect(res.left).toBe(200 + 242 + 6);
    expect(res.top).toBe(120 - 6);
    expect(res.top + base.firstItemOffset).toBe(120);
  });

  it('accounts for a section header offset above the first item', () => {
    const res = placeSubmenu({ ...base, rowTop: 180, firstItemOffset: 24 });
    expect(res.top).toBe(156);
    expect(res.flipped).toBe(false);
  });

  it('shifts up just enough when overflowing the window bottom with an 8px margin', () => {
    const res = placeSubmenu({ ...base, rowTop: 700, subHeight: 240 });
    expect(res.top).toBe(792 - 240);
    expect(res.top + 240).toBe(792);
    expect(res.maxHeight).toBe(240);
  });

  it('flips to the left side when there is no room on the right', () => {
    const res = placeSubmenu({ ...base, parentLeft: 950, rowTop: 200 });
    expect(res.flipped).toBe(true);
    expect(res.left).toBe(950 - 220 - 6);
    expect(res.top).toBe(200 - 6);
  });

  it('continues a leftward cascade where it fits and falls back to the right otherwise', () => {
    for (const [parentLeft, expectedLeft, flipped] of [[500, 274, true], [200, 448, false]] as const) {
      const res = placeSubmenu({ ...base, parentLeft, rowTop: 200, preferredSide: 'left' });
      expect(res.left).toBe(expectedLeft);
      expect(res.flipped).toBe(flipped);
    }
  });

  it('clamps to minTop and bounds maxHeight when submenu is taller than the viewport', () => {
    const res = placeSubmenu({ ...base, rowTop: 400, subHeight: 950 });
    expect(res.top).toBe(8);
    expect(res.maxHeight).toBe(792 - 8);
  });

  it('never shifts down past the hovered row even if the row sits high', () => {
    const res = placeSubmenu({ ...base, rowTop: 40, subHeight: 120 });
    expect(res.top).toBe(34);
  });
});

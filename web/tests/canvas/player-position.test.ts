import { expect, it, vi } from 'vitest';
import { isNearViewport, playerBarPosition } from '../../src/canvas/player';

it('places the measured bar in the safe visual viewport and updates it with the core anchor', () => {
  const playerPosition = vi.fn()
    .mockReturnValueOnce([101, 330])
    .mockReturnValueOnce([101, 258])
    .mockReturnValueOnce(null);
  const app = { playerPosition };
  const viewport = { left: 30, top: 50, width: 320, height: 340 };
  const safe = { left: 12, top: 8, right: 20, bottom: 18 };
  const size: [number, number] = [170, 42];

  expect(playerBarPosition(app, size, viewport, safe)).toEqual([71, 280]);
  expect(playerPosition).toHaveBeenCalledWith(170, 42, 42, 58, 288, 314);
  expect(playerBarPosition(app, size, viewport, safe)).toEqual([71, 208]);
  expect(playerBarPosition(app, size, viewport, safe)).toBeNull();
});

it('matches boxes inside the half-viewport margin around the screen and rejects boxes outside it', () => {
  const vw = 1000, vh = 600;
  // Margin extends to [-500..1500, -300..900].
  const cases: [string, { minX: number; minY: number; maxX: number; maxY: number }, boolean][] = [
    ['just inside left margin', { minX: -600, minY: 100, maxX: -499, maxY: 200 }, true],
    ['touching left margin boundary', { minX: -600, minY: 100, maxX: -500, maxY: 200 }, false],
    ['just inside right margin', { minX: 1499, minY: 100, maxX: 1600, maxY: 200 }, true],
    ['touching right margin boundary', { minX: 1500, minY: 100, maxX: 1600, maxY: 200 }, false],
    ['just inside top margin', { minX: 100, minY: -400, maxX: 200, maxY: -299 }, true],
    ['touching top margin boundary', { minX: 100, minY: -400, maxX: 200, maxY: -300 }, false],
    ['just inside bottom margin', { minX: 100, minY: 899, maxX: 200, maxY: 1000 }, true],
    ['outside bottom-right corner', { minX: 1600, minY: 1000, maxX: 1700, maxY: 1100 }, false],
    ['inside margin horizontally but outside vertically', { minX: 100, minY: 900, maxX: 200, maxY: 1000 }, false],
  ];
  for (const [, box, expected] of cases) {
    expect(isNearViewport(box, vw, vh)).toBe(expected);
  }
});

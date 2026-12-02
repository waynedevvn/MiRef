import { expect, it } from 'vitest';
import type { Subpath } from '../../src/canvas/protocol';
import { windingBands } from '../../src/canvas/winding';

const contour = (...points: number[]): Subpath => ({ closed: true, points: new Float32Array(points) });
const area = (bands: number[][]) => bands.reduce((sum, [lt, top, rt, , rb, bottom, lb]) =>
  sum + ((rt - lt) + (rb - lb)) * (bottom - top) / 2, 0);

it('fills the overlap of highlighter segments once and merges slabs with the same boundary edges', () => {
  const horizontal = contour(0, 0, 12, 0, 12, 4, 0, 4);
  const vertical = contour(8, 2, 12, 2, 12, 12, 8, 12);
  expect(windingBands([horizontal, vertical])).toEqual([
    [0, 0, 12, 0, 12, 4, 0, 4],
    [8, 4, 12, 4, 12, 12, 8, 12],
  ]);
});

it('keeps separate runs when opposite winding cancels the fill between them', () => {
  const stroke = contour(0, 0, 4, 0, 4, 12, 0, 12);
  const gap = contour(0, 4, 0, 8, 4, 8, 4, 4);
  expect(windingBands([stroke, gap])).toEqual([
    [0, 0, 4, 0, 4, 4, 0, 4],
    [0, 8, 4, 8, 4, 12, 0, 12],
  ]);
});

it('keeps both lobes where a pressure ribbon crosses itself', () => {
  const ribbon = contour(0, 0, 12, 12, 0, 12, 12, 0, 0, 0);
  expect(area(windingBands([ribbon]))).toBe(72);
});

it('keeps board coordinates when a long horizontal stroke sweeps across x', () => {
  const stroke = contour(5, 2, 105, 2, 105, 6, 5, 6);
  expect(windingBands([stroke])).toEqual([[5, 2, 5, 6, 105, 6, 105, 2]]);
});

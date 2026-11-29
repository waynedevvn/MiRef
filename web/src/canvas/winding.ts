import type { Subpath } from './protocol';

interface Edge {
  top: number;
  bottom: number;
  x: number;
  endX: number;
  slope: number;
  winding: number;
}

const xAt = (edge: Edge, y: number) => {
  if (y === edge.bottom) return edge.endX;
  return edge.x + (y - edge.top) * edge.slope;
};

/** Split a non-zero fill into disjoint trapezoids that Pixi can triangulate. */
export function windingBands(paths: Subpath[]): number[][] {
  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const { points } of paths) {
    for (let i = 0; i < points.length; i += 2) {
      minX = Math.min(minX, points[i]);
      maxX = Math.max(maxX, points[i]);
      minY = Math.min(minY, points[i + 1]);
      maxY = Math.max(maxY, points[i + 1]);
    }
  }
  // Use the longer axis to keep the active edge set small on long strokes.
  const transpose = maxX - minX > maxY - minY;
  const xIndex = transpose ? 1 : 0;
  const yIndex = 1 - xIndex;
  const edges: Edge[] = [];
  const cuts = new Set<number>();
  for (const { points } of paths) {
    if (points.length < 6) continue;
    for (let i = 0, prev = points.length - 2; i < points.length; prev = i, i += 2) {
      const ax = points[prev + xIndex], ay = points[prev + yIndex];
      const bx = points[i + xIndex], by = points[i + yIndex];
      if (ay === by) continue;
      const forward = ay < by;
      const [x, top, endX, bottom] = forward ? [ax, ay, bx, by] : [bx, by, ax, ay];
      edges.push({ top, bottom, x, endX, slope: (endX - x) / (bottom - top), winding: forward ? 1 : -1 });
      cuts.add(top);
      cuts.add(bottom);
    }
  }
  edges.sort((a, b) => a.top - b.top);

  // Between vertex and crossing heights the edge order cannot change.
  let active: Edge[] = [];
  for (const edge of edges) {
    active = active.filter(other => other.bottom > edge.top);
    for (const other of active) {
      const bottom = Math.min(edge.bottom, other.bottom);
      const startGap = edge.x - xAt(other, edge.top);
      const endGap = xAt(edge, bottom) - xAt(other, bottom);
      if (Math.sign(startGap) * Math.sign(endGap) === -1) {
        cuts.add(edge.top + (bottom - edge.top) * (startGap / (startGap - endGap)));
      }
    }
    active.push(edge);
  }

  const heights = [...cuts].sort((a, b) => a - b);
  const bands: number[][] = [];
  active = [];
  let next = 0;
  for (let i = 1; i < heights.length; i++) {
    const [top, bottom] = [heights[i - 1], heights[i]];
    const mid = top + (bottom - top) / 2;
    active = active.filter(edge => edge.bottom > top);
    while (next < edges.length && edges[next].top <= top) active.push(edges[next++]);
    const crossings = active.map(edge => ({ edge, x: xAt(edge, mid) })).sort((a, b) => a.x - b.x);
    let winding = 0;
    let left = crossings[0];
    for (let j = 0; j < crossings.length;) {
      const right = crossings[j];
      if (winding === 0) left = right;
      do {
        winding += crossings[j++].edge.winding;
      } while (j < crossings.length && crossings[j].x === right.x);
      if (winding === 0 && right.x > left.x) {
        const lt = xAt(left.edge, top), rt = xAt(right.edge, top);
        const lb = xAt(left.edge, bottom), rb = xAt(right.edge, bottom);
        bands.push(transpose
          ? [top, lt, top, rt, bottom, rb, bottom, lb]
          : [lt, top, rt, top, rb, bottom, lb, bottom]);
      }
    }
  }
  return bands;
}

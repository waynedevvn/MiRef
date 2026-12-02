import type { Subpath } from './protocol';

interface Edge {
  top: number;
  bottom: number;
  x: number;
  endX: number;
  slope: number;
  winding: number;
  midX: number;
  run?: BandRun;
}

interface BandRun {
  left: Edge;
  right: Edge;
  top: number;
  bottom: number;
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
      edges.push({ top, bottom, x, endX, slope: (endX - x) / (bottom - top), winding: forward ? 1 : -1, midX: x });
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
  const runs: BandRun[] = [];
  active = [];
  let next = 0;
  for (let i = 1; i < heights.length; i++) {
    const [top, bottom] = [heights[i - 1], heights[i]];
    const mid = top + (bottom - top) / 2;
    let remaining = 0;
    for (const edge of active) {
      if (edge.bottom > top) active[remaining++] = edge;
    }
    active.length = remaining;
    while (next < edges.length && edges[next].top <= top) active.push(edges[next++]);
    // Reuse the previous slab's order. Only newly active or crossing edges need to move.
    for (let j = 0; j < active.length; j++) {
      const edge = active[j];
      edge.midX = xAt(edge, mid);
      let k = j;
      while (k > 0 && active[k - 1].midX > edge.midX) {
        active[k] = active[k - 1];
        k--;
      }
      active[k] = edge;
    }
    let winding = 0;
    let left = active[0];
    for (let j = 0; j < active.length;) {
      const right = active[j];
      if (winding === 0) left = right;
      do {
        winding += active[j++].winding;
      } while (j < active.length && active[j].midX === right.midX);
      if (winding === 0 && right.midX > left.midX) {
        // The two straight boundary edges still describe one trapezoid across this cut.
        const run = left.run;
        if (run?.right === right && run.bottom === top) {
          run.bottom = bottom;
        } else {
          left.run = { left, right, top, bottom };
          runs.push(left.run);
        }
      }
    }
  }
  return runs.map(({ left, right, top, bottom }) => {
    const lt = xAt(left, top), rt = xAt(right, top);
    const lb = xAt(left, bottom), rb = xAt(right, bottom);
    return transpose
      ? [top, lt, top, rt, bottom, rb, bottom, lb]
      : [lt, top, rt, top, rb, bottom, lb, bottom];
  });
}

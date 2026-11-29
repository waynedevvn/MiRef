// Frame decoder and retained scene against the frames `cargo run -p ref-scene --example dump_frames` records.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { decodeFrame, filterMode, filterParam, Op } from '../../src/canvas/protocol';
import { Scene, contentBounds, screenBox } from '../../src/canvas/scene';

const dir = join(dirname(fileURLToPath(import.meta.url)), '../fixtures/frames');
interface Summary { file: string; name: string; bytes: number; nodes: number; images: number; draws: number; text_runs: number }
const summary: Summary[] = JSON.parse(readFileSync(join(dir, 'summary.json'), 'utf8'));
const read = (file: string) => new Uint8Array(readFileSync(join(dir, file)));

function imageCropFrame(flags: number, lasso: number[] = [], adjust: number[] = []) {
  const imageBytes = 1 + 4 + 2 + 4 + 1 + 8 + 24 + 1 + 4;
  const bytes = new Uint8Array(32 + imageBytes + adjust.length * 4 + (lasso.length ? 4 + lasso.length * 4 : 0) + 2);
  bytes.set(read(summary.find((s) => s.name === 'empty')!.file).subarray(0, 32));
  const view = new DataView(bytes.buffer);
  let offset = 32;
  const u8 = (value: number) => { view.setUint8(offset, value); offset++; };
  const u32 = (value: number) => { view.setUint32(offset, value, true); offset += 4; };
  const f32 = (value: number) => { view.setFloat32(offset, value, true); offset += 4; };
  u8(Op.IMAGE);
  u32(7);
  u8(0); // Asset source
  u8(0); // Still image
  u32(1);
  u8('a'.charCodeAt(0));
  u32(256);
  u32(128);
  [80, 60, 0.25, 0.125, 0.5, 0.75].forEach(f32);
  u8(flags);
  adjust.forEach(f32);
  if (lasso.length) {
    u32(lasso.length / 2);
    lasso.forEach(f32);
  }
  f32(6); // Radius follows the flags and any lasso coordinates.
  u8(Op.RESET);
  u8(Op.END);
  return bytes.subarray(0, offset);
}

describe('frame decoder', () => {
  it('has fixtures', () => expect(summary.length).toBeGreaterThan(5));

  for (const s of summary) {
    it(`counts match the summary: ${s.name}`, () => {
      const bytes = read(s.file);
      expect(bytes.byteLength).toBe(s.bytes);
      const frame = decodeFrame(bytes);
      let nodes = 0, images = 0, draws = 0, runs = 0;
      for (const op of frame.ops) {
        if (op.op === Op.NODE) nodes++;
        else if (op.op === Op.IMAGE) images++;
        else if (op.op === Op.GRAPHICS) draws += op.draws.length;
        else if (op.op === Op.TEXT) runs += op.runs.length;
      }
      expect({ nodes, images, draws, runs }).toEqual({ nodes: s.nodes, images: s.images, draws: s.draws, runs: s.text_runs });
      expect(frame.header.width).toBeGreaterThan(0);
    });
  }

  it('fails loudly on an unknown op', () => {
    const bytes = read(summary.find((s) => s.name === 'empty')!.file).slice();
    expect(bytes[bytes.length - 1]).toBe(Op.END);
    bytes[bytes.length - 1] = 42;
    expect(() => decodeFrame(bytes)).toThrow(/Unknown canvas operation: 42/);
  });

  it('fails on a bad magic, truncation and trailing bytes', () => {
    const good = read(summary[0].file);
    const magic = good.slice(); magic[0] ^= 0xff;
    expect(() => decodeFrame(magic)).toThrow(/Unsupported canvas protocol/);
    expect(() => decodeFrame(good.subarray(0, good.length - 7))).toThrow();
    const trailing = new Uint8Array(good.length + 1); trailing.set(good);
    expect(() => decodeFrame(trailing)).toThrow(/Trailing bytes/);
  });

  it('reads view filter modes from the header like gpu.rs', () => {
    expect(filterMode(1)).toBe(1);
    expect(filterMode(2 | (2 << 3) | (150 << 8))).toBe(2);
    expect(filterParam(2 | (2 << 3) | (150 << 8))).toBeCloseTo(1.5);
    expect(filterParam((3 << 3) | (255 << 8))).toBe(1);
    expect(filterMode(5 << 3)).toBe(5);
  });

  it.each([
    { shape: 'ellipse', flags: 0x11, lasso: [] },
    { shape: 'lasso', flags: 0x21, lasso: [0.25, 0, 1, 0, 0.5, 1] },
  ])('reads a $shape crop and the following radius', ({ flags, lasso }) => {
    const frame = decodeFrame(imageCropFrame(flags, lasso));
    expect(frame.ops).toEqual([
      {
        op: Op.IMAGE, id: 7, sourceKind: 0, media: 0, source: 'a', nativeW: 256, nativeH: 128,
        width: 80, height: 60, cropX: 0.25, cropY: 0.125, cropW: 0.5, cropH: 0.75,
        flags, adjust: undefined, lasso: lasso.length ? new Float32Array(lasso) : undefined, radius: 6,
      },
      { op: Op.RESET },
    ]);
  });

  it('reads adjustment values before the lasso and radius', () => {
    const adjust = [0.125, 0.25, -0.125, 0.375, -0.25, -0.375, 0.5, 0.625, -0.5, 0.125, 0.375, 0.875];
    const lasso = [0.25, 0, 1, 0, 0.5, 1];
    const { ops } = decodeFrame(imageCropFrame(0x29, lasso, adjust));
    expect(ops[0]).toMatchObject({
      op: Op.IMAGE, adjust: new Float32Array(adjust), lasso: new Float32Array(lasso), radius: 6,
    });
    expect(ops[1]).toEqual({ op: Op.RESET });
  });

  it('rejects reversed image levels', () => {
    const adjust = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0.75, 0.5, 0.25];
    expect(() => decodeFrame(imageCropFrame(0x08, [], adjust))).toThrow(/Invalid image adjustment/);
  });

  it('rejects out-of-range lasso coordinates', () => {
    expect(() => decodeFrame(imageCropFrame(0x20, [-0.25, 0, 1, 0, 0.5, 1]))).toThrow(/Invalid lasso point/);
  });

  it('reads a non-zero winding fill with its contour intact', () => {
    const bytes = new Uint8Array(32 + 10 + 4 + 5 + 24 + 12 + 1);
    bytes.set(read(summary.find(s => s.name === 'empty')!.file).subarray(0, 32));
    const view = new DataView(bytes.buffer);
    let offset = 32;
    const u8 = (v: number) => view.setUint8(offset++, v);
    const u32 = (v: number) => { view.setUint32(offset, v, true); offset += 4; };
    u8(Op.GRAPHICS); u32(7); u32(1); u8(5);
    u32(1); u8(1); u32(3);
    for (const point of [0, 0, 1, 0, 0, 1]) {
      view.setFloat32(offset, point, true);
      offset += 4;
    }
    u32(0x00ff0073); u32(0); u32(0); u8(Op.END);
    expect(decodeFrame(bytes).ops).toEqual([{ op: Op.GRAPHICS, id: 7, draws: [{
      geometry: { tag: 5, holes: false, paths: [{ closed: true, points: new Float32Array([0, 0, 1, 0, 0, 1]) }] },
      fill: 0x00ff0073, stroke: 0, strokeWidth: 0,
    }] }]);
  });
});

describe('retained scene', () => {
  for (const s of summary) {
    it(`keeps every node: ${s.name}`, () => {
      const scene = new Scene();
      scene.apply(decodeFrame(read(s.file)));
      expect(scene.nodes.size).toBe(s.nodes);
      let walked = 0;
      for (const n of scene.walk()) { walked++; void n; }
      expect(walked).toBe(s.nodes);
      let images = 0, runs = 0;
      for (const n of scene.nodes.values()) {
        if (n.content?.op === Op.IMAGE) images++;
        if (n.content?.op === Op.TEXT) runs += n.content.runs.length;
      }
      expect({ images, runs }).toEqual({ images: s.images, runs: s.text_runs });
    });
  }

  it('applies a view frame on top of the full frame and moves the world', () => {
    const scene = new Scene();
    const all = summary.find((s) => s.name === 'images-500-all')!;
    const view = summary.find((s) => s.name === 'images-500-view')!;
    scene.apply(decodeFrame(read(all.file)));
    scene.updateWorld();
    const before = [...scene.nodes.values()].find((n) => n.content?.op === Op.IMAGE)!;
    const box = screenBox(before.world, contentBounds(before.content)!);
    const changes = scene.apply(decodeFrame(read(view.file)));
    scene.updateWorld();
    expect(scene.nodes.size).toBe(all.nodes);
    expect(changes.reset).toBe(false);
    expect(changes.moved.size + changes.content.size).toBeGreaterThan(0);
    expect(Number.isFinite(box.minX)).toBe(true);
  });

  it('orders siblings by zIndex then order and removes subtrees', () => {
    const scene = new Scene();
    const node = (id: number, parent: number, z: number, order: number) => ({
      op: Op.NODE, id, parent, kind: 0, visible: true, z, order, a: 1, b: 0, c: 0, d: 1, tx: id, ty: 0, alpha: 0.5, tint: -1,
    } as const);
    const header = { seq: 1, width: 10, height: 10, dpr: 1, flags: 0, clear: 0 };
    // Child before its parent: adopted at the end of the frame.
    scene.apply({ header, ops: [node(4, 1, 0, 0), node(1, 0, 2, 0), node(2, 0, 1, 5), node(3, 0, 1, 2)] });
    expect(scene.root).toEqual([3, 2, 1]);
    expect(scene.nodes.get(1)!.children).toEqual([4]);
    scene.updateWorld();
    expect(scene.nodes.get(4)!.world[4]).toBe(5);
    expect(scene.nodes.get(4)!.worldAlpha).toBeCloseTo(0.25);
    const ch = scene.apply({ header, ops: [{ op: Op.REMOVE, id: 1 }] });
    expect([...ch.removed].sort()).toEqual([1, 4]);
    expect(scene.nodes.size).toBe(2);
    scene.apply({ header, ops: [{ op: Op.RESET }] });
    expect(scene.nodes.size).toBe(0);
  });
});

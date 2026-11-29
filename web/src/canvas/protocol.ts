// Binary decoder for docs/native-canvas.md (version 1), matching crates/ref-canvas/src/protocol.rs.
// Ported from the retained frame decoder implementation. Anything the format does not allow throws.

export const Op = { NODE: 1, REMOVE: 2, GRAPHICS: 3, IMAGE: 4, TEXT: 5, GRID: 6, PARTICLES: 7, END: 8, RESET: 9 } as const;
export type Op = (typeof Op)[keyof typeof Op];

/** Node kinds. */
export const Kind = { GROUP: 0, GRAPHICS: 1, IMAGE: 2, TEXT: 3, GRID: 4, PARTICLES: 5 } as const;

/** Header flag bits. */
export const Flag = { GRAYSCALE: 1, DARK: 2, TRANSPARENT: 4 } as const;

/** View filter mode of a header (bits 3..5), with the legacy grayscale bit as mode 1, like gpu.rs. */
export function filterMode(flags: number): number {
  const mode = (flags >> 3) & 7;
  return mode === 0 && (flags & Flag.GRAYSCALE) !== 0 ? 1 : mode;
}

/** Filter parameter (bits 8..15): contrast factor for mode 2, line-art threshold for mode 3. */
export function filterParam(flags: number): number {
  const raw = (flags >> 8) & 0xff;
  const mode = filterMode(flags);
  return mode === 2 ? raw / 100 : mode === 3 ? raw / 255 : 0;
}

const MAGIC = 0x4643524d;
const MAX_PACKET = 32 * 1024 * 1024;
const MAX_ELEMENTS = 1_000_000;

export interface FrameHeader {
  seq: number;
  width: number;
  height: number;
  dpr: number;
  flags: number;
  clear: number;
}

export interface NodeOp {
  op: typeof Op.NODE;
  id: number;
  parent: number;
  kind: number;
  visible: boolean;
  z: number;
  order: number;
  a: number;
  b: number;
  c: number;
  d: number;
  tx: number;
  ty: number;
  alpha: number;
  tint: number;
}

export interface RemoveOp {
  op: typeof Op.REMOVE;
  id: number;
}

export interface Subpath {
  closed: boolean;
  points: Float32Array;
}

export type Geometry =
  | { tag: 0; x: number; y: number; w: number; h: number }
  | { tag: 1; x: number; y: number; w: number; h: number; r: number }
  | { tag: 2; cx: number; cy: number; rx: number; ry: number }
  | { tag: 3 | 4 | 5; holes: boolean; paths: Subpath[] };

export interface DrawCmd {
  geometry: Geometry;
  fill: number;
  stroke: number;
  strokeWidth: number;
}

export interface GraphicsOp {
  op: typeof Op.GRAPHICS;
  id: number;
  draws: DrawCmd[];
}

export interface ImageOp {
  op: typeof Op.IMAGE;
  id: number;
  sourceKind: number;
  media: number;
  source: string;
  nativeW: number;
  nativeH: number;
  width: number;
  height: number;
  cropX: number;
  cropY: number;
  cropW: number;
  cropH: number;
  flags: number;
  adjust?: Float32Array;
  lasso?: Float32Array;
  radius: number;
}

export interface TextRun {
  text: string;
  family: string;
  size: number;
  weight: number;
  italic: boolean;
  color: number;
  spacing: number;
  x: number;
  baseline: number;
}

export interface TextOp {
  op: typeof Op.TEXT;
  id: number;
  runs: TextRun[];
}

export interface GridOp {
  op: typeof Op.GRID;
  id: number;
  style: number;
  width: number;
  height: number;
  spacing: number;
  offsetX: number;
  offsetY: number;
}

export interface ParticleRect {
  x: number;
  y: number;
  w: number;
  h: number;
  color: number;
}

export interface ParticlesOp {
  op: typeof Op.PARTICLES;
  id: number;
  particles: ParticleRect[];
}

export interface ResetOp {
  op: typeof Op.RESET;
}

export type DecodedOp =
  | NodeOp
  | RemoveOp
  | GraphicsOp
  | ImageOp
  | TextOp
  | GridOp
  | ParticlesOp
  | ResetOp;

export interface DecodedFrame {
  header: FrameHeader;
  ops: DecodedOp[];
}

const textDecoder = new TextDecoder();

class Reader {
  private view: DataView;
  private bytes: Uint8Array;
  pos = 0;
  private elements = 0;

  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }

  private ensure(n: number) {
    if (this.pos + n > this.bytes.byteLength) {
      throw new Error('Truncated canvas packet');
    }
  }

  u8(): number {
    this.ensure(1);
    const v = this.view.getUint8(this.pos);
    this.pos += 1;
    return v;
  }

  u16(): number {
    this.ensure(2);
    const v = this.view.getUint16(this.pos, true);
    this.pos += 2;
    return v;
  }

  u32(): number {
    this.ensure(4);
    const v = this.view.getUint32(this.pos, true);
    this.pos += 4;
    return v;
  }

  id(): number {
    const v = this.u32();
    if (v === 0) throw new Error('Node zero is reserved for the root');
    return v;
  }

  f32(): number {
    this.ensure(4);
    const v = this.view.getFloat32(this.pos, true);
    this.pos += 4;
    if (!Number.isFinite(v)) throw new Error('Non-finite canvas f32');
    return v;
  }

  f64(): number {
    this.ensure(8);
    const v = this.view.getFloat64(this.pos, true);
    this.pos += 8;
    if (!Number.isFinite(v) || Math.abs(v) > 1e100) {
      throw new Error('Invalid canvas f64');
    }
    return v;
  }

  positive(allowZero: boolean): number {
    const v = this.f32();
    if (v < 0 || (!allowZero && v === 0)) {
      throw new Error('Invalid canvas dimension');
    }
    return v;
  }

  bool(): boolean {
    const v = this.u8();
    if (v === 0) return false;
    if (v === 1) return true;
    throw new Error('Invalid canvas boolean');
  }

  count(minBytes: number): number {
    const n = this.u32();
    this.elements += n;
    const rem = this.bytes.byteLength - this.pos;
    if (this.elements > MAX_ELEMENTS || n > Math.floor(rem / minBytes)) {
      throw new Error('Canvas count exceeds packet limits');
    }
    return n;
  }

  str(): string {
    const n = this.u32();
    this.ensure(n);
    const slice = this.bytes.subarray(this.pos, this.pos + n);
    this.pos += n;
    return textDecoder.decode(slice);
  }

  geometry(): Geometry {
    const tag = this.u8();
    if (tag === 0) {
      return { tag: 0, x: this.f32(), y: this.f32(), w: this.f32(), h: this.f32() };
    }
    if (tag === 1) {
      return {
        tag: 1,
        x: this.f32(),
        y: this.f32(),
        w: this.f32(),
        h: this.f32(),
        r: this.positive(true),
      };
    }
    if (tag === 2) {
      return { tag: 2, cx: this.f32(), cy: this.f32(), rx: this.f32(), ry: this.f32() };
    }
    if (tag === 3 || tag === 4 || tag === 5) {
      const n = this.count(5);
      const paths: Subpath[] = new Array(n);
      for (let i = 0; i < n; i++) {
        const closed = this.bool();
        const ptCount = this.count(8);
        const points = new Float32Array(ptCount * 2);
        for (let j = 0; j < ptCount * 2; j++) {
          points[j] = this.f32();
        }
        paths[i] = { closed, points };
      }
      return { tag, holes: tag === 4, paths };
    }
    throw new Error(`Unknown canvas geometry tag: ${tag}`);
  }
}

export function decodeFrame(bytes: Uint8Array): DecodedFrame {
  if (bytes.byteLength > MAX_PACKET) {
    throw new Error('Canvas packet exceeds MAX_PACKET');
  }
  const r = new Reader(bytes);
  const magic = r.u32();
  const version = r.u32();
  if (magic !== MAGIC || version !== 1) {
    throw new Error(`Unsupported canvas protocol: magic=0x${magic.toString(16)} ver=${version}`);
  }
  const header: FrameHeader = {
    seq: r.u32(),
    width: r.positive(true),
    height: r.positive(true),
    dpr: r.positive(false),
    flags: r.u32(),
    clear: r.u32(),
  };
  const filterMode = (header.flags >> 3) & 7;
  if ((header.flags & ~0x0000ff3f) !== 0 || filterMode > 6 || header.dpr > 16) {
    throw new Error('Unsupported canvas flags or scale');
  }

  const ops: DecodedOp[] = [];
  while (true) {
    if (ops.length > MAX_ELEMENTS) {
      throw new Error('Too many canvas operations');
    }
    const op = r.u8();
    switch (op) {
      case Op.NODE: {
        const id = r.id();
        const parent = r.u32();
        const kind = r.u8();
        const flags = r.u8();
        if (kind > 5 || (flags & ~1) !== 0 || parent === id) {
          throw new Error('Invalid canvas node');
        }
        const z = r.f64();
        const order = r.u32();
        const a = r.f64();
        const b = r.f64();
        const c = r.f64();
        const d = r.f64();
        const tx = r.f64();
        const ty = r.f64();
        const alpha = r.f32();
        if (alpha < 0 || alpha > 1) throw new Error('Invalid node alpha');
        const tint = r.u32();
        ops.push({
          op: Op.NODE,
          id,
          parent,
          kind,
          visible: (flags & 1) !== 0,
          z,
          order,
          a,
          b,
          c,
          d,
          tx,
          ty,
          alpha,
          tint,
        });
        break;
      }
      case Op.REMOVE: {
        ops.push({ op: Op.REMOVE, id: r.id() });
        break;
      }
      case Op.GRAPHICS: {
        const id = r.id();
        const n = r.count(17);
        const draws: DrawCmd[] = new Array(n);
        for (let i = 0; i < n; i++) {
          draws[i] = {
            geometry: r.geometry(),
            fill: r.u32(),
            stroke: r.u32(),
            strokeWidth: r.positive(true),
          };
        }
        ops.push({ op: Op.GRAPHICS, id, draws });
        break;
      }
      case Op.IMAGE: {
        const id = r.id();
        const sourceKind = r.u8();
        const media = r.u8();
        if (sourceKind > 1 || media > 2) throw new Error('Invalid image source');
        const source = r.str();
        const nativeW = r.u32();
        const nativeH = r.u32();
        const width = r.positive(true);
        const height = r.positive(true);
        const cropX = r.f32();
        const cropY = r.f32();
        const cropW = r.f32();
        const cropH = r.f32();
        const flags = r.u8();
        if ((flags & ~0x3f) !== 0 || cropW < 0 || cropH < 0) {
          throw new Error('Invalid image flags or crop');
        }
        let adjust: Float32Array | undefined;
        if ((flags & 0x08) !== 0) {
          adjust = Float32Array.from({ length: 12 }, () => r.f32());
          const [exposure, contrast, highlights, shadows, saturation, temperature, tint,
            sepia, sharpness, black, mid, white] = adjust;
          if ([exposure, contrast, highlights, shadows, saturation, temperature, tint, sharpness]
            .some((v) => v < -1 || v > 1) || sepia < 0 || sepia > 1
            || black < 0 || white > 1 || black >= white
            || mid < Math.fround(0.05) || mid > Math.fround(0.95)) {
            throw new Error('Invalid image adjustment');
          }
        }
        let lasso: Float32Array | undefined;
        if ((flags & 0x20) !== 0) {
          const n = r.count(8);
          if (n < 3 || n > 4096) throw new Error('Invalid lasso crop');
          lasso = new Float32Array(n * 2);
          for (let i = 0; i < n; i++) {
            const u = r.f32();
            const v = r.f32();
            if (u < 0 || u > 1 || v < 0 || v > 1) throw new Error('Invalid lasso point');
            lasso[i * 2] = u;
            lasso[i * 2 + 1] = v;
          }
        }
        const radius = r.positive(true);
        ops.push({
          op: Op.IMAGE,
          id,
          sourceKind,
          media,
          source,
          nativeW,
          nativeH,
          width,
          height,
          cropX,
          cropY,
          cropW,
          cropH,
          flags,
          adjust,
          lasso,
          radius,
        });
        break;
      }
      case Op.TEXT: {
        const id = r.id();
        const n = r.count(31);
        const runs: TextRun[] = new Array(n);
        for (let i = 0; i < n; i++) {
          runs[i] = {
            text: r.str(),
            family: r.str(),
            size: r.positive(true),
            weight: r.u16(),
            italic: r.bool(),
            color: r.u32(),
            spacing: r.f32(),
            x: r.f32(),
            baseline: r.f32(),
          };
        }
        ops.push({ op: Op.TEXT, id, runs });
        break;
      }
      case Op.GRID: {
        const id = r.id();
        const style = r.u8();
        if (style < 1 || style > 2) throw new Error('Invalid grid style');
        ops.push({
          op: Op.GRID,
          id,
          style,
          width: r.positive(true),
          height: r.positive(true),
          spacing: r.positive(false),
          offsetX: r.f32(),
          offsetY: r.f32(),
        });
        break;
      }
      case Op.PARTICLES: {
        const id = r.id();
        const n = r.count(20);
        const particles: ParticleRect[] = new Array(n);
        for (let i = 0; i < n; i++) {
          particles[i] = {
            x: r.f32(),
            y: r.f32(),
            w: r.f32(),
            h: r.f32(),
            color: r.u32(),
          };
        }
        ops.push({ op: Op.PARTICLES, id, particles });
        break;
      }
      case Op.END: {
        if (r.pos !== bytes.byteLength) {
          throw new Error('Trailing bytes after canvas END');
        }
        return { header, ops };
      }
      case Op.RESET: {
        ops.push({ op: Op.RESET });
        break;
      }
      default:
        throw new Error(`Unknown canvas operation: ${op}`);
    }
  }
}

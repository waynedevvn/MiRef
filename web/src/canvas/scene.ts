// Retained scene for docs/native-canvas.md: the state every frame updates, kept apart from Pixi so a lost WebGL
// context can be rebuilt from it and so it can be tested without a GPU. No drawing rules live here: the frame says
// what to draw, this only keeps it, orders children (zIndex, then order) and multiplies transforms down the tree.
import {
  Kind,
  Op,
  type DecodedFrame,
  type FrameHeader,
  type GraphicsOp,
  type GridOp,
  type ImageOp,
  type NodeOp,
  type ParticlesOp,
  type TextOp,
} from './protocol';

export type Content = GraphicsOp | ImageOp | TextOp | GridOp | ParticlesOp;

export interface Bounds { minX: number; minY: number; maxX: number; maxY: number }

export interface SceneNode {
  id: number;
  parent: number;
  kind: number;
  visible: boolean;
  z: number;
  order: number;
  /** Local transform a, b, c, d, tx, ty (x' = a x + c y + tx, y' = b x + d y + ty). */
  local: [number, number, number, number, number, number];
  alpha: number;
  tint: number;
  content: Content | null;
  /** Bumped when `content` changes, so the player redraws only what changed. */
  contentVersion: number;
  children: number[];
  /** World transform, filled by `updateWorld`. */
  world: [number, number, number, number, number, number];
  worldAlpha: number;
  /** Visible through every ancestor. */
  shown: boolean;
}

/** What one frame changed, for the player. */
export interface Changes {
  reset: boolean;
  /** Nodes created, or whose kind changed (their display object must be made again). */
  created: Set<number>;
  removed: Set<number>;
  /** Nodes whose transform, alpha, tint, visibility or parent changed. */
  moved: Set<number>;
  content: Set<number>;
  /** Parents (0 = root) whose child order changed. */
  reordered: Set<number>;
}

const emptyChanges = (): Changes => ({
  reset: false,
  created: new Set(),
  removed: new Set(),
  moved: new Set(),
  content: new Set(),
  reordered: new Set(),
});

export class Scene {
  readonly nodes = new Map<number, SceneNode>();
  /** Root children, sorted. */
  readonly root: number[] = [];
  header: FrameHeader | null = null;
  /** Content that arrived before its node. */
  private early = new Map<number, Content>();
  /** Nodes whose parent does not exist yet; attached when it arrives. */
  private orphans = new Set<number>();

  apply(frame: DecodedFrame): Changes {
    const ch = emptyChanges();
    this.header = frame.header;
    for (const op of frame.ops) {
      switch (op.op) {
        case Op.RESET:
          this.clear();
          ch.reset = true;
          ch.created.clear();
          ch.removed.clear();
          ch.moved.clear();
          ch.content.clear();
          ch.reordered.clear();
          break;
        case Op.NODE:
          this.upsert(op, ch);
          break;
        case Op.REMOVE:
          this.remove(op.id, ch);
          break;
        case Op.GRAPHICS:
        case Op.IMAGE:
        case Op.TEXT:
        case Op.GRID:
        case Op.PARTICLES:
          this.setContent(op, ch);
          break;
      }
    }
    this.adopt(ch);
    for (const parent of ch.reordered) this.sortChildren(parent);
    return ch;
  }

  clear() {
    this.nodes.clear();
    this.root.length = 0;
    this.early.clear();
    this.orphans.clear();
  }

  children(parent: number): number[] {
    return parent === 0 ? this.root : this.nodes.get(parent)?.children ?? [];
  }

  private upsert(op: NodeOp, ch: Changes) {
    let node = this.nodes.get(op.id);
    if (node && node.kind !== op.kind) {
      // Same id, other kind: the display object changes type. Keep the children.
      node.kind = op.kind;
      node.content = null;
      node.contentVersion++;
      ch.created.add(op.id);
    }
    if (!node) {
      node = {
        id: op.id,
        parent: -1,
        kind: op.kind,
        visible: op.visible,
        z: op.z,
        order: op.order,
        local: [op.a, op.b, op.c, op.d, op.tx, op.ty],
        alpha: op.alpha,
        tint: op.tint,
        content: null,
        contentVersion: 0,
        children: [],
        world: [1, 0, 0, 1, 0, 0],
        worldAlpha: 1,
        shown: true,
      };
      this.nodes.set(op.id, node);
      ch.created.add(op.id);
      ch.removed.delete(op.id);
      const early = this.early.get(op.id);
      if (early) {
        this.early.delete(op.id);
        this.assign(node, early, ch);
      }
    }
    if (node.parent !== op.parent) {
      this.detach(node);
      node.parent = op.parent;
      this.attach(node, ch);
      ch.moved.add(op.id);
    } else if (node.z !== op.z || node.order !== op.order) {
      ch.reordered.add(node.parent);
    }
    node.z = op.z;
    node.order = op.order;
    const l = node.local;
    if (
      node.visible !== op.visible || node.alpha !== op.alpha || node.tint !== op.tint ||
      l[0] !== op.a || l[1] !== op.b || l[2] !== op.c || l[3] !== op.d || l[4] !== op.tx || l[5] !== op.ty
    ) {
      ch.moved.add(op.id);
    }
    node.visible = op.visible;
    node.alpha = op.alpha;
    node.tint = op.tint;
    l[0] = op.a; l[1] = op.b; l[2] = op.c; l[3] = op.d; l[4] = op.tx; l[5] = op.ty;
  }

  private attach(node: SceneNode, ch: Changes) {
    if (node.parent !== 0 && !this.nodes.has(node.parent)) {
      this.orphans.add(node.id);
      return;
    }
    this.children(node.parent).push(node.id);
    ch.reordered.add(node.parent);
  }

  private detach(node: SceneNode) {
    this.orphans.delete(node.id);
    if (node.parent < 0) return;
    const list = this.children(node.parent);
    const at = list.indexOf(node.id);
    if (at >= 0) list.splice(at, 1);
  }

  private adopt(ch: Changes) {
    for (const id of [...this.orphans]) {
      const node = this.nodes.get(id);
      if (!node) { this.orphans.delete(id); continue; }
      if (this.nodes.has(node.parent)) {
        this.orphans.delete(id);
        this.attach(node, ch);
        ch.moved.add(id);
      }
    }
  }

  private remove(id: number, ch: Changes) {
    const node = this.nodes.get(id);
    this.early.delete(id);
    if (!node) return;
    for (const child of [...node.children]) this.remove(child, ch);
    this.detach(node);
    this.nodes.delete(id);
    ch.removed.add(id);
    ch.created.delete(id);
    ch.moved.delete(id);
    ch.content.delete(id);
  }

  private setContent(op: Content, ch: Changes) {
    const node = this.nodes.get(op.id);
    if (!node) {
      this.early.set(op.id, op);
      return;
    }
    this.assign(node, op, ch);
  }

  private assign(node: SceneNode, op: Content, ch: Changes) {
    node.content = op;
    node.contentVersion++;
    ch.content.add(node.id);
  }

  private sortChildren(parent: number) {
    const list = this.children(parent);
    list.sort((a, b) => {
      const na = this.nodes.get(a)!;
      const nb = this.nodes.get(b)!;
      return na.z - nb.z || na.order - nb.order;
    });
  }

  /** Multiplies transforms and alpha down the tree (root coordinates are CSS pixels). */
  updateWorld() {
    const walk = (ids: number[], p: readonly number[], alpha: number, shown: boolean) => {
      for (const id of ids) {
        const n = this.nodes.get(id);
        if (!n) continue;
        const [a, b, c, d, tx, ty] = n.local;
        const w = n.world;
        w[0] = p[0] * a + p[2] * b;
        w[1] = p[1] * a + p[3] * b;
        w[2] = p[0] * c + p[2] * d;
        w[3] = p[1] * c + p[3] * d;
        w[4] = p[0] * tx + p[2] * ty + p[4];
        w[5] = p[1] * tx + p[3] * ty + p[5];
        n.worldAlpha = alpha * n.alpha;
        n.shown = shown && n.visible;
        if (n.children.length) walk(n.children, w, n.worldAlpha, n.shown);
      }
    };
    walk(this.root, [1, 0, 0, 1, 0, 0], 1, true);
  }

  /** Every node in draw order (parents before children, siblings by zIndex then order). */
  *walk(ids: number[] = this.root): Generator<SceneNode> {
    for (const id of ids) {
      const n = this.nodes.get(id);
      if (!n) continue;
      yield n;
      if (n.children.length) yield* this.walk(n.children);
    }
  }
}

/** Local box of what a node draws, for culling and LOD. Null when it draws nothing or covers everything. */
export function contentBounds(c: Content | null): Bounds | null {
  if (!c) return null;
  switch (c.op) {
    case Op.IMAGE:
      return { minX: 0, minY: 0, maxX: c.width, maxY: c.height };
    case Op.GRID:
      return { minX: 0, minY: 0, maxX: c.width, maxY: c.height };
    case Op.GRAPHICS: {
      const b = empty();
      for (const d of c.draws) {
        const pad = (d.stroke & 0xff) !== 0 ? d.strokeWidth / 2 : 0;
        const g = d.geometry;
        if (g.tag === 0 || g.tag === 1) grow(b, g.x - pad, g.y - pad, g.x + g.w + pad, g.y + g.h + pad);
        else if (g.tag === 2) grow(b, g.cx - g.rx - pad, g.cy - g.ry - pad, g.cx + g.rx + pad, g.cy + g.ry + pad);
        else for (const p of g.paths) for (let i = 0; i < p.points.length; i += 2) {
          grow(b, p.points[i] - pad, p.points[i + 1] - pad, p.points[i] + pad, p.points[i + 1] + pad);
        }
      }
      return b.minX <= b.maxX ? b : null;
    }
    case Op.PARTICLES: {
      const b = empty();
      for (const p of c.particles) grow(b, p.x, p.y, p.x + p.w, p.y + p.h);
      return b.minX <= b.maxX ? b : null;
    }
    case Op.TEXT: {
      // Text extent is only known after layout in the core; this box is wide on purpose (culling only).
      const b = empty();
      for (const r of c.runs) {
        const width = r.size * (r.text.length + 2);
        grow(b, r.x - r.size, r.baseline - r.size * 1.5, r.x + width, r.baseline + r.size * 0.75);
      }
      return b.minX <= b.maxX ? b : null;
    }
  }
}

const empty = (): Bounds => ({ minX: Infinity, minY: Infinity, maxX: -Infinity, maxY: -Infinity });
function grow(b: Bounds, x0: number, y0: number, x1: number, y1: number) {
  if (x0 < b.minX) b.minX = x0;
  if (y0 < b.minY) b.minY = y0;
  if (x1 > b.maxX) b.maxX = x1;
  if (y1 > b.maxY) b.maxY = y1;
}

/** Screen box of a local box under a world transform. */
export function screenBox(w: readonly number[], b: Bounds): Bounds {
  const xs = [b.minX, b.maxX, b.maxX, b.minX];
  const ys = [b.minY, b.minY, b.maxY, b.maxY];
  const out = empty();
  for (let i = 0; i < 4; i++) {
    const x = w[0] * xs[i] + w[2] * ys[i] + w[4];
    const y = w[1] * xs[i] + w[3] * ys[i] + w[5];
    grow(out, x, y, x, y);
  }
  return out;
}

/** Largest scale factor of a transform (its longer axis). */
export const worldScale = (w: readonly number[]) => Math.max(Math.hypot(w[0], w[1]), Math.hypot(w[2], w[3]));

export { Kind };

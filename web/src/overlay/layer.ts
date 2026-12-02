import './overlay.css';
import { cssCursor } from './cursors';
import type {
  CaretPart,
  CursorPart,
  LabelAnchor,
  LabelPart,
  LinePart,
  Overlay,
  OverlayPart,
  RectPart,
} from './types';

const SVG_NS = 'http://www.w3.org/2000/svg';
const PEER_ARROW_PATH = 'M2 2 L15 7.5 L9.5 9.8 L7 15.5 Z';

export interface OverlayLayerOptions {
  /** Parent element into which the `.miref-overlay` layer is mounted. */
  host: HTMLElement;
  /** Element whose CSS `cursor` property tracks `Overlay.cursor` (typically the canvas host). */
  cursorTarget?: HTMLElement | null;
}

interface BaseNode {
  kind: OverlayPart['kind'];
  el: HTMLDivElement;
  stamp: number;
}

interface RectNode extends BaseNode {
  kind: 'rect';
  x: number;
  y: number;
  w: number;
  h: number;
  fill: string;
  border: string;
  radius: number;
  angle: number;
}

interface LineNode extends BaseNode {
  kind: 'line';
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  color: string;
  width: number;
  dashed: boolean;
}

interface LabelNode extends BaseNode {
  kind: 'label';
  dotEl: HTMLSpanElement;
  textEl: HTMLSpanElement;
  secEl: HTMLSpanElement;
  x: number;
  y: number;
  anchor: LabelAnchor;
  styleName: string;
  text: string;
  secondary: string;
  bg: string;
  border: string;
  color: string;
  dot: string;
  opacity: number;
}

interface CursorNode extends BaseNode {
  kind: 'cursor';
  pathEl: SVGPathElement;
  tagEl: HTMLSpanElement;
  x: number;
  y: number;
  name: string;
  color: string;
  edge: string;
  ink: string;
  opacity: number;
}

interface CaretNode extends BaseNode {
  kind: 'caret';
  x: number;
  y: number;
  w: number;
  h: number;
  color: string;
  collapsed: boolean;
  angle: number;
  baseline: number;
  slant: number;
}

type ManagedNode = RectNode | LineNode | LabelNode | CursorNode | CaretNode;

/** Parse an `Overlay` JSON string returned by `App.overlay()`. Returns `null` for null/empty/invalid JSON. */
export function parseOverlay(input: string | Overlay | null): Overlay | null {
  if (input === null) return null;
  if (typeof input !== 'string') return input;
  if (!input) return null;
  try {
    const parsed = JSON.parse(input) as Overlay;
    if (!parsed || !Array.isArray(parsed.parts)) return null;
    return parsed;
  } catch {
    return null;
  }
}

/** Return the screen caret rectangle `[x, y, width, height]` from an `Overlay`, if one is present. */
export function findCaretRect(overlay: Overlay | null): [number, number, number, number] | null {
  if (!overlay) return null;
  for (let i = 0; i < overlay.parts.length; i++) {
    const part = overlay.parts[i];
    if (part.kind === 'caret') return part.rect;
  }
  return null;
}

/** Place an upright box at `x, y`, turned `angle` radians about its centre (the default transform origin). */
function placeTransform(x: number, y: number, angle: number): string {
  const move = `translate3d(${x}px, ${y}px, 0)`;
  return angle ? `${move} rotate(${angle}rad)` : move;
}

/** Caret box turned `angle` about its centre, its upright strokes leaning `slant` rad about the baseline. */
function caretTransform(x: number, y: number, angle: number, h: number, baseline: number, slant: number): string {
  const base = placeTransform(x, y, angle);
  if (!slant) return base;
  const dy = baseline - h / 2;
  return `${base} translateY(${dy}px) skewX(${-slant}rad) translateY(${-dy}px)`;
}

function anchorTransform(x: number, y: number, anchor: LabelAnchor): string {
  switch (anchor) {
    case 'topLeft':
      return `translate3d(${x}px, ${y}px, 0)`;
    case 'topCenter':
      return `translate3d(${x}px, ${y}px, 0) translateX(-50%)`;
    case 'center':
      return `translate3d(${x}px, ${y}px, 0) translate(-50%, -50%)`;
    case 'bottomLeft':
      return `translate3d(${x}px, ${y}px, 0) translateY(-100%)`;
    case 'bottomRight':
      return `translate3d(${x}px, ${y}px, 0) translate(-100%, -100%)`;
    case 'viewportBottomRight':
      return 'none';
  }
}

/**
 * Keyed DOM layer that paints `ref_scene::Overlay` primitives above the canvas and syncs the
 * canvas CSS cursor. Designed to run inside the same animation frame as `FramePlayer.apply()`.
 */
export class OverlayLayer {
  readonly root: HTMLDivElement;
  private cursorTarget: HTMLElement | null;
  private readonly nodes = new Map<string, ManagedNode>();
  private stamp = 0;
  private lastCursorName = '';
  private lastOverlay: Overlay | null = null;
  private destroyed = false;
  private readonly onWindowFocus = () => {
    this.root.classList.toggle('is-unfocused', !this.root.ownerDocument.hasFocus());
    if (this.root.ownerDocument.hasFocus()) {
      this.root.querySelectorAll('.miref-ov-caret').forEach((caret) => {
        caret.getAnimations().forEach((animation) => { animation.currentTime = 0; });
      });
    }
  };

  constructor(options: OverlayLayerOptions) {
    this.cursorTarget = options.cursorTarget ?? null;
    const doc = options.host.ownerDocument;
    const root = doc.createElement('div');
    root.className = 'miref-overlay';
    root.setAttribute('aria-hidden', 'true');
    options.host.appendChild(root);
    this.root = root;
    doc.defaultView?.addEventListener('focus', this.onWindowFocus);
    doc.defaultView?.addEventListener('blur', this.onWindowFocus);
    this.onWindowFocus();
  }

  /** Replace the element whose CSS `cursor` is updated from `Overlay.cursor`. */
  setCursorTarget(target: HTMLElement | null): void {
    this.cursorTarget = target;
    this.lastCursorName = '';
    if (this.lastOverlay) this.applyCursor(this.lastOverlay.cursor);
  }

  /** Most recently applied `Overlay`, or `null` when cleared. */
  current(): Overlay | null {
    return this.lastOverlay;
  }

  /** Screen caret rectangle `[x, y, width, height]` from the current overlay, if any. */
  caretRect(): [number, number, number, number] | null {
    return findCaretRect(this.lastOverlay);
  }

  /** Number of currently mounted keyed overlay nodes. */
  size(): number {
    return this.nodes.size;
  }

  /**
   * Apply one `Overlay` (JSON string from `App.overlay()`, parsed `Overlay`, or `null` to clear).
   * Reuses DOM elements by `part.key` and mutates only changed properties.
   */
  apply(input: string | Overlay | null): Overlay | null {
    if (this.destroyed) return null;
    const overlay = parseOverlay(input);
    this.lastOverlay = overlay;

    if (!overlay) {
      this.clearNodes();
      this.applyCursor('default');
      return null;
    }

    this.applyCursor(overlay.cursor);

    const stamp = ++this.stamp;
    const parts = overlay.parts;
    const root = this.root;
    const prevSize = this.nodes.size;
    let reused = 0;
    let cursorNode: ChildNode | null = root.firstChild;

    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      let managed = this.nodes.get(part.key);

      if (managed && managed.kind !== part.kind) {
        if (managed.el === cursorNode) cursorNode = cursorNode.nextSibling;
        managed.el.remove();
        this.nodes.delete(part.key);
        managed = undefined;
      }

      if (!managed) {
        managed = this.createNode(part);
        this.nodes.set(part.key, managed);
        if (cursorNode) {
          root.insertBefore(managed.el, cursorNode);
        } else {
          root.appendChild(managed.el);
        }
      } else {
        if (managed.stamp !== stamp) reused += 1;
        this.updateNode(managed, part);
        if (managed.el === cursorNode) {
          cursorNode = cursorNode.nextSibling;
        } else if (cursorNode) {
          root.insertBefore(managed.el, cursorNode);
        } else {
          root.appendChild(managed.el);
        }
      }
      managed.stamp = stamp;
    }

    if (reused < prevSize) {
      for (const [key, node] of this.nodes) {
        if (node.stamp !== stamp) {
          node.el.remove();
          this.nodes.delete(key);
        }
      }
    }

    return overlay;
  }

  /** Remove all overlay DOM nodes, reset the cursor target, and detach `.miref-overlay`. */
  destroy(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.root.ownerDocument.defaultView?.removeEventListener('focus', this.onWindowFocus);
    this.root.ownerDocument.defaultView?.removeEventListener('blur', this.onWindowFocus);
    this.clearNodes();
    if (this.cursorTarget && this.lastCursorName) {
      this.cursorTarget.style.cursor = '';
    }
    this.lastCursorName = '';
    this.lastOverlay = null;
    this.root.remove();
  }

  private clearNodes(): void {
    if (this.nodes.size === 0) return;
    for (const node of this.nodes.values()) {
      node.el.remove();
    }
    this.nodes.clear();
  }

  private applyCursor(name: string): void {
    const resolvedName = name || 'default';
    if (resolvedName === this.lastCursorName) return;
    this.lastCursorName = resolvedName;
    if (this.cursorTarget) {
      this.cursorTarget.style.cursor = cssCursor(resolvedName);
    }
  }

  private createNode(part: OverlayPart): ManagedNode {
    const doc = this.root.ownerDocument;
    switch (part.kind) {
      case 'rect': {
        const el = doc.createElement('div');
        el.className = 'miref-ov-rect';
        el.dataset.overlayKey = part.key;
        el.dataset.overlayKind = 'rect';
        const node: RectNode = {
          kind: 'rect',
          el,
          stamp: 0,
          x: NaN,
          y: NaN,
          w: NaN,
          h: NaN,
          fill: '',
          border: '',
          radius: NaN,
          angle: NaN,
        };
        this.updateRect(node, part);
        return node;
      }
      case 'line': {
        const el = doc.createElement('div');
        el.className = 'miref-ov-line';
        el.dataset.overlayKey = part.key;
        el.dataset.overlayKind = 'line';
        const node: LineNode = {
          kind: 'line',
          el,
          stamp: 0,
          x1: NaN,
          y1: NaN,
          x2: NaN,
          y2: NaN,
          color: '',
          width: NaN,
          dashed: false,
        };
        this.updateLine(node, part);
        return node;
      }
      case 'label': {
        const el = doc.createElement('div');
        el.className = 'miref-ov-label';
        el.dataset.overlayKey = part.key;
        el.dataset.overlayKind = 'label';
        const dotEl = doc.createElement('span');
        dotEl.className = 'miref-ov-dot';
        dotEl.style.display = 'none';
        const textEl = doc.createElement('span');
        textEl.className = 'miref-ov-text';
        const secEl = doc.createElement('span');
        secEl.className = 'miref-ov-secondary';
        secEl.style.display = 'none';
        el.append(dotEl, textEl, secEl);
        const node: LabelNode = {
          kind: 'label',
          el,
          dotEl,
          textEl,
          secEl,
          stamp: 0,
          x: NaN,
          y: NaN,
          anchor: part.anchor,
          styleName: '',
          text: '',
          secondary: '',
          bg: '',
          border: '',
          color: '',
          dot: '',
          opacity: NaN,
        };
        this.updateLabel(node, part, true);
        return node;
      }
      case 'cursor': {
        const el = doc.createElement('div');
        el.className = 'miref-ov-cursor';
        el.dataset.overlayKey = part.key;
        el.dataset.overlayKind = 'cursor';
        const svg = doc.createElementNS(SVG_NS, 'svg');
        svg.setAttribute('class', 'miref-ov-cursor-svg');
        svg.setAttribute('viewBox', '0 0 18 18');
        svg.setAttribute('width', '15');
        svg.setAttribute('height', '15');
        svg.setAttribute('aria-hidden', 'true');
        const pathEl = doc.createElementNS(SVG_NS, 'path');
        pathEl.setAttribute('d', PEER_ARROW_PATH);
        pathEl.setAttribute('stroke-width', '1.2');
        svg.appendChild(pathEl);
        const tagEl = doc.createElement('span');
        tagEl.className = 'miref-ov-cursor-tag';
        el.append(svg, tagEl);
        const node: CursorNode = {
          kind: 'cursor',
          el,
          pathEl,
          tagEl,
          stamp: 0,
          x: NaN,
          y: NaN,
          name: '',
          color: '',
          edge: '',
          ink: '',
          opacity: NaN,
        };
        this.updateCursor(node, part, true);
        return node;
      }
      case 'caret': {
        const el = doc.createElement('div');
        el.className = 'miref-ov-caret';
        el.dataset.overlayKey = part.key;
        el.dataset.overlayKind = 'caret';
        const node: CaretNode = {
          kind: 'caret',
          el,
          stamp: 0,
          x: NaN,
          y: NaN,
          w: NaN,
          h: NaN,
          color: '',
          collapsed: false,
          angle: NaN,
          baseline: NaN,
          slant: NaN,
        };
        this.updateCaret(node, part, true);
        return node;
      }
    }
  }

  private updateNode(node: ManagedNode, part: OverlayPart): void {
    switch (part.kind) {
      case 'rect':
        this.updateRect(node as RectNode, part);
        break;
      case 'line':
        this.updateLine(node as LineNode, part);
        break;
      case 'label':
        this.updateLabel(node as LabelNode, part, false);
        break;
      case 'cursor':
        this.updateCursor(node as CursorNode, part, false);
        break;
      case 'caret':
        this.updateCaret(node as CaretNode, part, false);
        break;
    }
  }

  private updateRect(node: RectNode, part: RectPart): void {
    const s = node.el.style;
    const [x, y, w, h] = part.rect;
    const angle = part.angle ?? 0;
    if (x !== node.x || y !== node.y || angle !== node.angle) {
      node.x = x;
      node.y = y;
      node.angle = angle;
      s.transform = placeTransform(x, y, angle);
    }
    if (w !== node.w) {
      node.w = w;
      s.width = `${w}px`;
    }
    if (h !== node.h) {
      node.h = h;
      s.height = `${h}px`;
    }
    const fill = part.fill ?? 'transparent';
    if (fill !== node.fill) {
      node.fill = fill;
      s.backgroundColor = fill;
    }
    const border =
      part.stroke && part.strokeWidth > 0
        ? `${part.strokeWidth}px ${part.dashed ? 'dashed' : 'solid'} ${part.stroke}`
        : 'none';
    if (border !== node.border) {
      node.border = border;
      s.border = border;
    }
    if (part.radius !== node.radius) {
      node.radius = part.radius;
      s.borderRadius = part.radius > 0 ? `${part.radius}px` : '0';
    }
  }

  private updateLine(node: LineNode, part: LinePart): void {
    const [x1, y1] = part.from;
    const [x2, y2] = part.to;
    const geomChanged =
      x1 !== node.x1 || y1 !== node.y1 || x2 !== node.x2 || y2 !== node.y2 || part.width !== node.width;
    const paintChanged =
      part.color !== node.color || part.width !== node.width || part.dashed !== node.dashed;

    if (!geomChanged && !paintChanged) return;

    node.x1 = x1;
    node.y1 = y1;
    node.x2 = x2;
    node.y2 = y2;
    node.color = part.color;
    node.width = part.width;
    node.dashed = part.dashed;

    const s = node.el.style;
    const dx = x2 - x1;
    const dy = y2 - y1;
    const thickness = Math.max(part.width, 0.5);

    if (Math.abs(dy) < 1e-4) {
      // Axis-aligned horizontal line.
      const left = Math.min(x1, x2);
      const len = Math.max(Math.abs(dx), thickness);
      s.transformOrigin = '0 0';
      s.transform = `translate3d(${left}px, ${y1}px, 0)`;
      s.width = `${len}px`;
      s.height = `${thickness}px`;
      if (part.dashed) {
        s.backgroundColor = 'transparent';
        s.borderTop = `${thickness}px dashed ${part.color}`;
        s.borderLeft = 'none';
      } else {
        s.backgroundColor = part.color;
        s.borderTop = 'none';
        s.borderLeft = 'none';
      }
    } else if (Math.abs(dx) < 1e-4) {
      // Axis-aligned vertical line.
      const top = Math.min(y1, y2);
      const len = Math.max(Math.abs(dy), thickness);
      s.transformOrigin = '0 0';
      s.transform = `translate3d(${x1}px, ${top}px, 0)`;
      s.width = `${thickness}px`;
      s.height = `${len}px`;
      if (part.dashed) {
        s.backgroundColor = 'transparent';
        s.borderLeft = `${thickness}px dashed ${part.color}`;
        s.borderTop = 'none';
      } else {
        s.backgroundColor = part.color;
        s.borderTop = 'none';
        s.borderLeft = 'none';
      }
    } else {
      // Arbitrary diagonal line segment.
      const len = Math.hypot(dx, dy);
      const angle = Math.atan2(dy, dx);
      s.transformOrigin = '0 50%';
      s.transform = `translate3d(${x1}px, ${y1 - thickness / 2}px, 0) rotate(${angle}rad)`;
      s.width = `${len}px`;
      s.height = `${thickness}px`;
      if (part.dashed) {
        s.backgroundColor = 'transparent';
        s.borderTop = `${thickness}px dashed ${part.color}`;
        s.borderLeft = 'none';
      } else {
        s.backgroundColor = part.color;
        s.borderTop = 'none';
        s.borderLeft = 'none';
      }
    }
  }

  private updateLabel(node: LabelNode, part: LabelPart, force: boolean): void {
    const s = node.el.style;
    const [x, y] = part.at;

    if (force || x !== node.x || y !== node.y || part.anchor !== node.anchor) {
      node.x = x;
      node.y = y;
      node.anchor = part.anchor;
      if (part.anchor === 'viewportBottomRight') {
        s.left = 'auto';
        s.top = 'auto';
        s.right = `${x}px`;
        s.bottom = `${y}px`;
        s.transform = 'none';
      } else {
        s.left = '0';
        s.top = '0';
        s.right = 'auto';
        s.bottom = 'auto';
        s.transform = anchorTransform(x, y, part.anchor);
      }
    }

    const styleChanged = force || part.style !== node.styleName;
    if (styleChanged) {
      node.styleName = part.style;
      node.el.dataset.labelStyle = part.style;
    }

    if (force || part.text !== node.text) {
      node.text = part.text;
      node.textEl.textContent = part.text;
    }

    const secondary = part.secondary ?? '';
    const secChanged = force || secondary !== node.secondary;
    if (secChanged) {
      node.secondary = secondary;
      if (secondary) {
        node.secEl.textContent = secondary;
        node.secEl.style.display = '';
      } else {
        node.secEl.textContent = '';
        node.secEl.style.display = 'none';
      }
    }
    if (styleChanged || secChanged) {
      node.el.classList.toggle('is-mono', part.style === 'mediaBadge' && !secondary);
    }

    const dot = part.dot ?? '';
    if (force || dot !== node.dot) {
      node.dot = dot;
      if (dot) {
        node.dotEl.style.backgroundColor = dot;
        node.dotEl.style.display = '';
      } else {
        node.dotEl.style.display = 'none';
      }
      node.el.classList.toggle('has-dot', Boolean(dot));
    }

    const bg = part.bg ?? 'transparent';
    if (force || bg !== node.bg) {
      node.bg = bg;
      s.backgroundColor = bg;
    }

    const border = part.border ? `1px solid ${part.border}` : 'none';
    if (force || border !== node.border) {
      node.border = border;
      s.border = border;
    }

    const color = part.color ?? '';
    if (force || color !== node.color) {
      node.color = color;
      s.color = color;
    }

    if (force || part.opacity !== node.opacity) {
      node.opacity = part.opacity;
      s.opacity = part.opacity === 1 ? '' : String(part.opacity);
    }
  }

  private updateCursor(node: CursorNode, part: CursorPart, force: boolean): void {
    const s = node.el.style;
    const [x, y] = part.at;
    if (force || x !== node.x || y !== node.y) {
      node.x = x;
      node.y = y;
      s.transform = `translate3d(${x}px, ${y}px, 0)`;
    }
    if (force || part.color !== node.color) {
      node.color = part.color;
      node.pathEl.setAttribute('fill', part.color);
      node.tagEl.style.backgroundColor = part.color;
    }
    if (force || part.edge !== node.edge) {
      node.edge = part.edge;
      node.pathEl.setAttribute('stroke', part.edge);
    }
    if (force || part.ink !== node.ink) {
      node.ink = part.ink;
      node.tagEl.style.color = part.ink;
    }
    if (force || part.name !== node.name) {
      node.name = part.name;
      node.tagEl.textContent = part.name;
      node.tagEl.style.display = part.name ? '' : 'none';
    }
    if (force || part.opacity !== node.opacity) {
      node.opacity = part.opacity;
      s.opacity = part.opacity === 1 ? '' : String(part.opacity);
    }
  }

  private updateCaret(node: CaretNode, part: CaretPart, force: boolean): void {
    const s = node.el.style;
    const [x, y, w, h] = part.rect;
    const angle = part.angle ?? 0;
    const baseline = part.baseline ?? h;
    const slant = part.slant ?? 0;
    const moved = x !== node.x || y !== node.y || angle !== node.angle;
    if (force || moved || h !== node.h || baseline !== node.baseline || slant !== node.slant) {
      node.x = x;
      node.y = y;
      node.angle = angle;
      node.baseline = baseline;
      node.slant = slant;
      s.transform = caretTransform(x, y, angle, h, baseline, slant);
      if (!force && moved) node.el.getAnimations().forEach((animation) => { animation.currentTime = 0; });
    }
    if (force || w !== node.w) {
      node.w = w;
      s.width = `${w}px`;
    }
    if (force || h !== node.h) {
      node.h = h;
      s.height = `${h}px`;
    }
    if (force || part.color !== node.color) {
      node.color = part.color;
      s.backgroundColor = part.color;
    }
    if (force || part.collapsed !== node.collapsed) {
      node.collapsed = part.collapsed;
      node.el.classList.toggle('is-collapsed', part.collapsed);
      node.el.dataset.collapsed = part.collapsed ? 'true' : 'false';
    }
  }
}

import { describe, expect, it } from 'vitest';
import { OverlayLayer, type Overlay } from '../../src/overlay';

class FakeClassList {
  private set = new Set<string>();
  toggle(name: string, force?: boolean): boolean {
    const next = force ?? !this.set.has(name);
    if (next) this.set.add(name);
    else this.set.delete(name);
    return next;
  }
  contains(name: string): boolean {
    return this.set.has(name);
  }
}

class FakeNode {
  tagName: string;
  className = '';
  textContent = '';
  dataset: Record<string, string> = {};
  style: Record<string, string> = {};
  classList = new FakeClassList();
  attributes = new Map<string, string>();
  children: FakeNode[] = [];
  parentNode: FakeNode | null = null;
  ownerDocument: FakeDocument;

  constructor(doc: FakeDocument, tag: string) {
    this.ownerDocument = doc;
    this.tagName = tag.toUpperCase();
  }

  get firstChild(): FakeNode | null {
    return this.children[0] ?? null;
  }

  get nextSibling(): FakeNode | null {
    if (!this.parentNode) return null;
    const idx = this.parentNode.children.indexOf(this);
    return idx >= 0 ? (this.parentNode.children[idx + 1] ?? null) : null;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  appendChild(child: FakeNode): FakeNode {
    if (child.parentNode) child.remove();
    child.parentNode = this;
    this.children.push(child);
    return child;
  }

  append(...nodes: FakeNode[]): void {
    for (const n of nodes) this.appendChild(n);
  }

  insertBefore(child: FakeNode, ref: FakeNode | null): FakeNode {
    if (!ref) return this.appendChild(child);
    if (child.parentNode) child.remove();
    const idx = this.children.indexOf(ref);
    if (idx < 0) return this.appendChild(child);
    child.parentNode = this;
    this.children.splice(idx, 0, child);
    return child;
  }

  remove(): void {
    if (!this.parentNode) return;
    const idx = this.parentNode.children.indexOf(this);
    if (idx >= 0) this.parentNode.children.splice(idx, 1);
    this.parentNode = null;
  }

  querySelectorAll(): FakeNode[] {
    return [];
  }
}

class FakeDocument {
  defaultView = {
    addEventListener() {},
    removeEventListener() {},
  };
  hasFocus(): boolean {
    return true;
  }
  createElement(tag: string): FakeNode {
    return new FakeNode(this, tag);
  }
}

function makeHudOverlay(text: string, dot?: string, at: [number, number] = [200, 140]): Overlay {
  return {
    cursor: 'crosshair',
    selectionBox: null,
    topLabelLift: 0,
    contextMenuAt: null,
    parts: [
      {
        kind: 'label',
        key: 'pointer-hud',
        at,
        anchor: 'topCenter',
        style: 'hud',
        text,
        bg: 'rgba(20, 18, 16, 0.92)',
        border: '#d6a45b',
        color: '#f6f1e9',
        dot,
        opacity: 1,
      },
    ],
  };
}

describe('OverlayLayer pointer HUD pill', () => {
  it('renders swatch + text, reuses the node across updates, and removes on clear', () => {
    const doc = new FakeDocument();
    const host = new FakeNode(doc, 'div');
    const layer = new OverlayLayer({ host: host as unknown as HTMLElement });

    // Colour probe HUD with swatch dot.
    layer.apply(makeHudOverlay('#AA2211', '#aa2211', [200, 140]));
    expect(layer.size()).toBe(1);
    const root = layer.root as unknown as FakeNode;
    const pill = root.children[0];
    expect(pill.dataset.overlayKey).toBe('pointer-hud');
    expect(pill.dataset.labelStyle).toBe('hud');
    expect(pill.classList.contains('has-dot')).toBe(true);
    const [dotEl, textEl] = pill.children;
    expect(dotEl.style.backgroundColor).toBe('#aa2211');
    expect(dotEl.style.display).toBe('');
    expect(textEl.textContent).toBe('#AA2211');

    // Update to Opacity % HUD (no swatch): reuses the exact same DOM node and hides the swatch dot.
    layer.apply(makeHudOverlay('Opacity 60 %', undefined, [240, 140]));
    expect(root.children[0]).toBe(pill);
    expect(pill.classList.contains('has-dot')).toBe(false);
    expect(dotEl.style.display).toBe('none');
    expect(textEl.textContent).toBe('Opacity 60 %');
    expect(pill.style.transform).toContain('240px');

    // Clearing removes the HUD pill.
    layer.apply({ cursor: 'default', selectionBox: null, topLabelLift: 0, contextMenuAt: null, parts: [] });
    expect(layer.size()).toBe(0);
    expect(root.children).toHaveLength(0);

    layer.destroy();
  });
});

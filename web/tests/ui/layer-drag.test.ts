import { describe, expect, it } from 'vitest';
import {
  LAYER_AUTOSCROLL_EDGE_PX,
  LAYER_AUTOSCROLL_MAX_STEP_PX,
  LAYER_OUTDENT_ZONE_PX,
  computeAutoScrollDelta,
  computeLayerDropTarget,
  isLayerDragBlockedTarget,
  parseLayerRowId,
  type LayerRowBox,
} from '../../src/ui/layerDrag';

function row(id: string, top: number, opts?: { indented?: boolean; kind?: 'row' | 'page' }): LayerRowBox {
  return {
    id,
    indented: opts?.indented ?? false,
    kind: opts?.kind ?? 'row',
    isGroup: id.startsWith('group:'),
    top,
    bottom: top + 30,
  };
}

describe('layerDrag helpers', () => {
  it('parses row, indented row, group row, and page row ids', () => {
    expect(parseLayerRowId('layers:row:img-1')).toEqual({
      id: 'img-1',
      indented: false,
      kind: 'row',
      isGroup: false,
    });
    expect(parseLayerRowId('layers:row:indent:note-1')).toEqual({
      id: 'note-1',
      indented: true,
      kind: 'row',
      isGroup: false,
    });
    expect(parseLayerRowId('layers:row:indent:group:g1')).toEqual({
      id: 'group:g1',
      indented: true,
      kind: 'row',
      isGroup: true,
    });
    expect(parseLayerRowId('layers:page:p1')).toEqual({
      id: 'p1',
      indented: false,
      kind: 'page',
      isGroup: false,
    });
    expect(parseLayerRowId('layers:item:img-1')).toBeNull();
    expect(parseLayerRowId('layers:row:')).toBeNull();
  });

  it('blocks drag start on nested action and rename controls', () => {
    for (const id of [
      'layers:toggle:g1',
      'layers:vis:img-1',
      'layers:lock:img-1',
      'layers:delete:img-1',
      'layers:delete-page:p1',
      'layers:rename:img-1',
      'layers:rename-btn:img-1',
      'layers:page-up:p1',
      'layers:page-down:p1',
      'layers:status:linked:img-1',
      'layers:info:img-1',
    ]) {
      expect(isLayerDragBlockedTarget(id), id).toBe(true);
    }
    expect(isLayerDragBlockedTarget('layers:item:img-1')).toBe(false);
    expect(isLayerDragBlockedTarget('layers:row:img-1')).toBe(false);
  });

  it('computes reorder targets matching core reorder_onto direction', () => {
    const rows = [row('a', 0), row('b', 32), row('c', 64), row('d', 96)];

    // Drag d (idx 3) up over top half of b (idx 1): before b -> reorder d:b (core puts d above b).
    expect(
      computeLayerDropTarget({
        src: rows[3],
        srcIndex: 3,
        rows,
        pointerX: 100,
        pointerY: 36,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'before',
      visualIndex: 1,
      targetId: 'b',
      eventId: 'layers:reorder:d:b',
    });

    // Drag d (idx 3) up over bottom half of b (idx 1): after b == before c -> reorder d:c.
    expect(
      computeLayerDropTarget({
        src: rows[3],
        srcIndex: 3,
        rows,
        pointerX: 100,
        pointerY: 56,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'after',
      visualIndex: 1,
      targetId: 'c',
      eventId: 'layers:reorder:d:c',
    });

    // Drag a (idx 0) down over bottom half of c (idx 2): after c -> reorder a:c.
    expect(
      computeLayerDropTarget({
        src: rows[0],
        srcIndex: 0,
        rows,
        pointerX: 100,
        pointerY: 88,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'after',
      visualIndex: 2,
      targetId: 'c',
      eventId: 'layers:reorder:a:c',
    });

    // Drag a (idx 0) down over top half of c (idx 2): before c == after b -> reorder a:b.
    expect(
      computeLayerDropTarget({
        src: rows[0],
        srcIndex: 0,
        rows,
        pointerX: 100,
        pointerY: 68,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'before',
      visualIndex: 2,
      targetId: 'b',
      eventId: 'layers:reorder:a:b',
    });

    // Dropping right next to original slot is a no-op.
    expect(
      computeLayerDropTarget({
        src: rows[0],
        srcIndex: 0,
        rows,
        pointerX: 100,
        pointerY: 36,
        listLeft: 10,
      }),
    ).toBeNull();
  });

  it('reparents onto group rows without redirecting reorder seams through a group', () => {
    const rows = [row('a', 0), row('group:g1', 32), row('b', 64, { indented: true }), row('c', 96)];

    // Hovering group row emits reparent into group.
    expect(
      computeLayerDropTarget({
        src: rows[0],
        srcIndex: 0,
        rows,
        pointerX: 100,
        pointerY: 46,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'into',
      visualIndex: 1,
      targetId: 'group:g1',
      eventId: 'layers:reparent:a:group:g1',
    });

    // Dragging group onto itself is ignored.
    expect(
      computeLayerDropTarget({
        src: rows[1],
        srcIndex: 1,
        rows,
        pointerX: 100,
        pointerY: 46,
        listLeft: 10,
      }),
    ).toBeNull();

    // Dragging a (idx 0) over top half of b (idx 2) must NOT redirect through prev group:g1.
    expect(
      computeLayerDropTarget({
        src: rows[0],
        srcIndex: 0,
        rows,
        pointerX: 100,
        pointerY: 68,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'after',
      visualIndex: 2,
      targetId: 'b',
      eventId: 'layers:reorder:a:b',
    });
  });

  it('outdents an indented row to root when dropped in the left gutter', () => {
    const rows = [row('group:g1', 0), row('child', 32, { indented: true }), row('top', 64)];

    expect(
      computeLayerDropTarget({
        src: rows[1],
        srcIndex: 1,
        rows,
        pointerX: 10 + LAYER_OUTDENT_ZONE_PX - 2,
        pointerY: 46,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'outdent',
      visualIndex: 1,
      targetId: 'root',
      eventId: 'layers:reparent:child:root',
    });

    // Non-indented row in the left gutter still reorders normally.
    expect(
      computeLayerDropTarget({
        src: rows[2],
        srcIndex: 2,
        rows,
        pointerX: 10 + 4,
        pointerY: 36,
        listLeft: 10,
      })?.mode,
    ).toBe('before');
  });

  it('reorders page rows and rejects mismatched kinds', () => {
    const pages = [row('p1', 0, { kind: 'page' }), row('p2', 32, { kind: 'page' })];
    expect(
      computeLayerDropTarget({
        src: pages[0],
        srcIndex: 0,
        rows: pages,
        pointerX: 100,
        pointerY: 54,
        listLeft: 10,
      }),
    ).toEqual({
      mode: 'after',
      visualIndex: 1,
      targetId: 'p2',
      eventId: 'layers:reorder:p1:p2',
    });

    expect(
      computeLayerDropTarget({
        src: row('x', 0),
        srcIndex: 0,
        rows: pages,
        pointerX: 100,
        pointerY: 40,
        listLeft: 10,
      }),
    ).toBeNull();
  });

  it('computes edge auto-scroll velocity', () => {
    expect(computeAutoScrollDelta(200, 100, 400)).toBe(0);
    expect(computeAutoScrollDelta(100, 100, 400)).toBe(-LAYER_AUTOSCROLL_MAX_STEP_PX);
    expect(computeAutoScrollDelta(400, 100, 400)).toBe(LAYER_AUTOSCROLL_MAX_STEP_PX);
    expect(computeAutoScrollDelta(100 + LAYER_AUTOSCROLL_EDGE_PX - 1, 100, 400)).toBeLessThan(0);
    expect(computeAutoScrollDelta(400 - LAYER_AUTOSCROLL_EDGE_PX + 1, 100, 400)).toBeGreaterThan(0);
  });
});

import { describe, expect, it } from 'vitest';
import { computePopoverPlacement, type Rect } from '../../src/ui/popoverPosition';

function overlaps(a: Rect, b: Rect): boolean {
  const w = Math.min(a.left + a.width, b.left + b.width) - Math.max(a.left, b.left);
  const h = Math.min(a.top + a.height, b.top + b.height) - Math.max(a.top, b.top);
  return w > 0 && h > 0;
}

describe('computePopoverPlacement', () => {
  it('opens Selection Bar popovers above when bar sits above the selected item', () => {
    const bar: Rect = { left: 400, top: 220, width: 320, height: 40 };
    const anchor: Rect = { left: 410, top: 224, width: 32, height: 32 };
    const item: [number, number, number, number] = [420, 300, 200, 140];

    const res = computePopoverPlacement({
      anchor,
      bar,
      selectionBox: item,
      popW: 220,
      popH: 180,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
    });

    const popRect: Rect = { left: res.left, top: res.top, width: 220, height: Math.min(180, res.maxHeight) };
    const itemRect: Rect = { left: item[0], top: item[1], width: item[2], height: item[3] };
    expect(res.side).toBe('above');
    expect(overlaps(popRect, bar)).toBe(false);
    expect(overlaps(popRect, itemRect)).toBe(false);
  });

  it('opens Selection Bar popovers below when bar sits below an item near the top edge', () => {
    const bar: Rect = { left: 400, top: 210, width: 320, height: 40 };
    const anchor: Rect = { left: 410, top: 214, width: 32, height: 32 };
    const item: [number, number, number, number] = [420, 40, 200, 130];

    const res = computePopoverPlacement({
      anchor,
      bar,
      selectionBox: item,
      popW: 264,
      popH: 360,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
    });

    const popRect: Rect = { left: res.left, top: res.top, width: 264, height: Math.min(360, res.maxHeight) };
    const itemRect: Rect = { left: item[0], top: item[1], width: item[2], height: item[3] };
    expect(res.side).toBe('below');
    expect(overlaps(popRect, bar)).toBe(false);
    expect(overlaps(popRect, itemRect)).toBe(false);
  });

  it('caps height above the Selection Bar instead of covering the edited item when tall popover is tight above', () => {
    const bar: Rect = { left: 400, top: 220, width: 320, height: 40 };
    const anchor: Rect = { left: 410, top: 224, width: 32, height: 32 };
    const item: [number, number, number, number] = [400, 300, 320, 200];

    const res = computePopoverPlacement({
      anchor,
      bar,
      selectionBox: item,
      popW: 264,
      popH: 380,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
    });

    const popRect: Rect = { left: res.left, top: res.top, width: 264, height: Math.min(380, res.maxHeight) };
    const itemRect: Rect = { left: item[0], top: item[1], width: item[2], height: item[3] };
    expect(res.side).toBe('above');
    expect(res.top + res.maxHeight).toBeLessThanOrEqual(anchor.top - 6);
    expect(overlaps(popRect, bar)).toBe(false);
    expect(overlaps(popRect, itemRect)).toBe(false);
  });

  it('places the Adjust Color panel beside the image instead of collapsing when above and below are tight', () => {
    const bar: Rect = { left: 400, top: 70, width: 320, height: 40 };
    const anchor: Rect = { left: 410, top: 74, width: 32, height: 32 };
    const item: [number, number, number, number] = [420, 120, 200, 400];

    const res = computePopoverPlacement({
      anchor,
      bar,
      selectionBox: item,
      popW: 296,
      popH: 480,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
      keepClearOfSelection: true,
    });

    const itemRect: Rect = { left: item[0], top: item[1], width: item[2], height: item[3] };
    const popRect: Rect = { left: res.left, top: res.top, width: 296, height: Math.min(480, res.maxHeight) };
    expect(res.side).toBe('beside');
    expect(res.left).toBe(item[0] + item[2] + 6);
    expect(res.maxHeight).toBeGreaterThanOrEqual(480);
    expect(overlaps(popRect, bar)).toBe(false);
    expect(overlaps(popRect, itemRect)).toBe(false);
  });

  it('places the Adjust Color panel beside the hero image in the 23-markup-adjust 1440x900 geometry', () => {
    const bar: Rect = { left: 330, top: 66, width: 780, height: 40 };
    const anchor: Rect = { left: 835, top: 70, width: 75, height: 30 };
    const item: [number, number, number, number] = [454, 173, 536, 314];

    const res = computePopoverPlacement({
      anchor,
      bar,
      selectionBox: item,
      popW: 296,
      popH: 540,
      minLeft: 8,
      maxRight: 1432,
      minTop: 8,
      maxBottom: 892,
      gap: 6,
      keepClearOfSelection: true,
    });

    const itemRect: Rect = { left: item[0], top: item[1], width: item[2], height: item[3] };
    const popRect: Rect = { left: res.left, top: res.top, width: 296, height: Math.min(540, res.maxHeight) };
    expect(res.side).toBe('beside');
    expect(res.maxHeight).toBeGreaterThanOrEqual(540);
    expect(overlaps(popRect, bar)).toBe(false);
    expect(overlaps(popRect, itemRect)).toBe(false);
  });

  it('keeps the Adjust Color panel below the bar when the bar sits under the image', () => {
    const bar: Rect = { left: 400, top: 410, width: 320, height: 40 };
    const anchor: Rect = { left: 410, top: 414, width: 32, height: 32 };
    const item: [number, number, number, number] = [420, 100, 200, 250];

    const res = computePopoverPlacement({
      anchor,
      bar,
      selectionBox: item,
      popW: 296,
      popH: 480,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
      keepClearOfSelection: true,
    });

    const itemRect: Rect = { left: item[0], top: item[1], width: item[2], height: item[3] };
    const popRect: Rect = { left: res.left, top: res.top, width: 296, height: Math.min(480, res.maxHeight) };
    expect(res.side).toBe('below');
    expect(res.top).toBe(bar.top + bar.height + 6);
    expect(overlaps(popRect, bar)).toBe(false);
    expect(overlaps(popRect, itemRect)).toBe(false);
  });

  it('uses the larger clear space below the bar in the 1280 by 800 Adjust Color capture', () => {
    const placement = computePopoverPlacement({
      anchor: { left: 753, top: 308, width: 75, height: 30 },
      bar: { left: 270, top: 303, width: 740, height: 40 },
      selectionBox: [627, 383, 26, 34],
      popW: 296,
      popH: 581,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
      keepClearOfSelection: true,
    });

    expect(placement).toEqual({ side: 'below', left: 753, top: 349, maxHeight: 443 });
  });

  it('opens bottom dock popovers above the dock without covering the trigger', () => {
    const dockTrigger: Rect = { left: 580, top: 744, width: 36, height: 36 };
    const res = computePopoverPlacement({
      anchor: dockTrigger,
      popW: 264,
      popH: 220,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
      preferAbove: true,
    });

    const popRect: Rect = { left: res.left, top: res.top, width: 264, height: Math.min(220, res.maxHeight) };
    expect(res.side).toBe('above');
    expect(overlaps(popRect, dockTrigger)).toBe(false);
  });

  it('centres the compact Shapes palette on its trigger', () => {
    const dockTrigger: Rect = { left: 600, top: 744, width: 30, height: 30 };
    const res = computePopoverPlacement({
      anchor: dockTrigger,
      popW: 92,
      popH: 172,
      minLeft: 8,
      maxRight: 1272,
      minTop: 8,
      maxBottom: 792,
      gap: 6,
      preferAbove: true,
      centerOnAnchor: true,
    });

    expect(res.side).toBe('above');
    expect(res.left + 92 / 2).toBe(dockTrigger.left + 30 / 2);
    expect(res.top + 172).toBe(dockTrigger.top - 6);
  });
});

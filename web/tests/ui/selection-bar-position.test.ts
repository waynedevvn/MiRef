import { describe, expect, it } from 'vitest';
import { placeSelectionBar, type SelectionBarPin } from '../../src/ui/selectionBarPosition';

const BASE = {
  topLabelLift: 0,
  barSize: [300, 40] as [number, number],
  viewportWidth: 1280,
  viewportHeight: 800,
  safeInsets: { top: 0, right: 0, bottom: 0, left: 0 },
  dockStacked: false,
};

describe('placeSelectionBar', () => {
  it('prefers above when there is room and stays steady as text grows downward', () => {
    const first = placeSelectionBar({ ...BASE, box: [400, 300, 200, 40], editing: true }, null);
    const grown = placeSelectionBar({ ...BASE, box: [400, 300, 200, 200], editing: true }, first.pin);
    expect(first.pos.top).toBeLessThan(300);
    expect(grown.pos).toEqual(first.pos);
  });

  it('pins a below-fallback bar as rotated text changes projected position and size', () => {
    const editing = { ...BASE, editing: true, editKey: 'rotated-text-at-camera-1' };
    // Near the top of the canvas: no room above, so the bar falls back below the item.
    const first = placeSelectionBar({ ...editing, box: [400, 50, 200, 40] }, null);
    expect(first.pos.top).toBeGreaterThanOrEqual(90);
    expect(first.pin).not.toBeNull();

    // Growing by several lines (even past where below would normally flip back above) keeps the pin.
    const step1 = placeSelectionBar({ ...editing, box: [350, 45, 310, 240] }, first.pin);
    expect(step1.pos).toEqual(first.pos);

    const step2 = placeSelectionBar({ ...editing, box: [140, 15, 520, 720] }, step1.pin);
    expect(step2.pos).toEqual(first.pos);

    const panned = placeSelectionBar(
      { ...editing, box: [450, 220, 310, 240], editKey: 'rotated-text-at-camera-2' },
      step1.pin,
    );
    expect(panned.pos).not.toEqual(first.pos);

    // A newly measured wider toolbar size releases the pin so controls stay onscreen.
    const wider = placeSelectionBar(
      { ...BASE, box: [1050, 50, 200, 40], barSize: [200, 40], editing: true },
      null,
    );
    const measured = placeSelectionBar(
      { ...BASE, box: [1050, 50, 200, 40], barSize: [480, 40], editing: true },
      wider.pin as SelectionBarPin | null,
    );
    expect(measured.pos.left + 480).toBeLessThanOrEqual(BASE.viewportWidth - 14);

    // Ending the edit releases the pin and follows the grown box again.
    const after = placeSelectionBar({ ...editing, box: [350, 45, 310, 240], editing: false }, step1.pin);
    expect(after.pin).toBeNull();
    expect(after.pos.top).toBeGreaterThan(first.pos.top);
  });
});

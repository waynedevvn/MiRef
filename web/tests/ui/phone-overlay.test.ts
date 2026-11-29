import { describe, expect, it } from 'vitest';
import type { UiNode } from '../../src/ui/types';
import { topPhoneOverlay } from '../../src/ui/phoneOverlay';

function stack(id: string, children: UiNode[] = []): UiNode {
  return { id, widget: { type: 'stack', gap: 0 }, children };
}

function popover(id: string, open: boolean, children: UiNode[] = []): UiNode {
  return { id, widget: { type: 'popover', open, trigger: stack(`${id}:trigger`) }, children };
}

function overlay(properties: UiNode | null) {
  return topPhoneOverlay({
    isPhone: true,
    mainMenu: null,
    contextMenu: null,
    bars: [['selection', null], ['dock', null]],
    properties,
  });
}

describe('topPhoneOverlay', () => {
  it('closes the Adjust Color popover inside Properties before the Properties sheet itself', () => {
    const open = overlay(stack('properties', [stack('properties:adjust:controls', [popover('properties:adjust:popover', true)])]));
    expect(open).toEqual({ panel: 'properties', id: 'properties:adjust:popover', close: 'key' });

    const closed = overlay(stack('properties', [popover('properties:adjust:popover', false)]));
    expect(closed).toEqual({ panel: 'properties', id: 'properties:close', close: 'click' });
  });
});

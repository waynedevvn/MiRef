import type { UiNode } from './types';

/** A phone menu or sheet that Escape / the Android back button closes. */
export interface PhoneOverlay {
  panel: string;
  id: string;
  close: 'key' | 'click';
}

/** Id of the open popover in a panel tree, if any. */
export function openPopoverIn(node: UiNode): string | null {
  if (node.widget.type === 'popover' && node.widget.open) return node.id;
  for (const child of node.children) {
    const id = openPopoverIn(child);
    if (id) return id;
  }
  return null;
}

/**
 * The top phone menu or sheet which Escape / Android back closes (spec 2026-11-22): the app menu
 * sheet, then a context menu, a bar's menu or sheet, then the properties sheet. A popover opened
 * inside properties (Adjust Color) is dismissed first; the sheet itself only closes once none is open.
 */
export function topPhoneOverlay(input: {
  isPhone: boolean;
  mainMenu: UiNode | null;
  contextMenu: UiNode | null;
  bars: ReadonlyArray<readonly [string, UiNode | null]>;
  properties: UiNode | null;
}): PhoneOverlay | null {
  if (!input.isPhone) return null;
  if (input.mainMenu && input.mainMenu.children.length > 1) {
    return { panel: 'mainMenu', id: 'menu:close', close: 'click' };
  }
  if (input.contextMenu) return { panel: 'contextMenu', id: input.contextMenu.id, close: 'key' };
  for (const [name, node] of input.bars) {
    const id = node ? openPopoverIn(node) : null;
    if (id) return { panel: name, id, close: 'key' };
  }
  if (input.properties) {
    const id = openPopoverIn(input.properties);
    if (id) return { panel: 'properties', id, close: 'key' };
    return { panel: 'properties', id: 'properties:close', close: 'click' };
  }
  return null;
}

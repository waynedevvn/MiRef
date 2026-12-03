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
 * sheet, then a context menu, a bar's menu or sheet, then a side panel's sheet. Dismiss a popover
 * inside a sheet before closing the sheet itself.
 */
export function topPhoneOverlay(input: {
  isPhone: boolean;
  mainMenu: UiNode | null;
  contextMenu: UiNode | null;
  bars: ReadonlyArray<readonly [string, UiNode | null]>;
  properties: UiNode | null;
  comments?: UiNode | null;
  itemComments?: UiNode | null;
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
  const sheets = [
    ['itemComments', input.itemComments, 'comments:item-close'],
    ['comments', input.comments, 'comments:close'],
    ['properties', input.properties, 'properties:close'],
  ] as const;
  for (const [panel, node, closeId] of sheets) {
    if (!node) continue;
    const id = openPopoverIn(node);
    if (id) return { panel, id, close: 'key' };
    return { panel, id: closeId, close: 'click' };
  }
  return null;
}

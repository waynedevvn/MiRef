export interface Rect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface PopoverPlacementInput {
  anchor: Rect;
  popW: number;
  popH: number;
  minLeft: number;
  maxRight: number;
  minTop: number;
  maxBottom: number;
  gap: number;
  preferRight?: boolean;
  /** Prefer opening above the trigger (e.g. bottom dock popovers). */
  preferAbove?: boolean;
  /** Centre the popover on the trigger instead of aligning its left edge (e.g. the dock Shapes palette). */
  centerOnAnchor?: boolean;
  /** Bounding box of the selection bar containing this popover, if any. */
  bar?: Rect | null;
  /** Screen bounding box `[x, y, w, h]` of the selected/edited canvas item, if any. */
  selectionBox?: [number, number, number, number] | null;
  /**
   * Fit the Adjust Color panel in the larger clear space above or below the bar.
   */
  keepClearOfSelection?: boolean;
}

export interface PopoverPlacement {
  left: number;
  top: number;
  maxHeight: number;
  side: 'above' | 'below' | 'beside';
}

/** Matches `ref_core::panels::selection::ADJUST_POPOVER_MIN_HEIGHT`. */
const ADJUST_POPOVER_MIN_HEIGHT = 280;

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), Math.max(min, max));
}

function overlapArea(a: Rect, b: Rect): number {
  const w = Math.min(a.left + a.width, b.left + b.width) - Math.max(a.left, b.left);
  const h = Math.min(a.top + a.height, b.top + b.height) - Math.max(a.top, b.top);
  return w > 0 && h > 0 ? w * h : 0;
}

/**
 * Place a floating popover or select menu inside the safe viewport so it never covers
 * the clicked control, its containing bar, or the selected canvas item (matches
 * `ref_core::panels::selection::popover_side`).
 */
export function computePopoverPlacement(input: PopoverPlacementInput): PopoverPlacement {
  const {
    anchor,
    popW,
    popH,
    minLeft,
    maxRight,
    minTop,
    maxBottom,
    gap,
    preferRight = false,
    preferAbove = false,
    centerOnAnchor = false,
    bar = null,
    selectionBox = null,
    keepClearOfSelection = false,
  } = input;

  const availH = Math.max(40, maxBottom - minTop);
  const rawLeft = centerOnAnchor
    ? anchor.left + anchor.width / 2 - popW / 2
    : preferRight
      ? anchor.left + anchor.width - popW
      : anchor.left;
  const left = clamp(rawLeft, minLeft, maxRight - popW);

  const refTop = bar ? Math.min(anchor.top, bar.top) : anchor.top;
  const refBottom = bar ? Math.max(anchor.top + anchor.height, bar.top + bar.height) : anchor.top + anchor.height;
  const spaceBelow = maxBottom - (refBottom + gap);
  const spaceAbove = refTop - gap - minTop;

  const candidate = (side: 'above' | 'below'): { top: number; maxHeight: number; rect: Rect; fits: boolean } => {
    if (side === 'above') {
      if (spaceAbove >= popH) {
        const top = refTop - gap - popH;
        return { top, maxHeight: popH, rect: { left, top, width: popW, height: popH }, fits: true };
      }
      if (spaceAbove >= 80) {
        const fitH = Math.min(popH, spaceAbove);
        const top = refTop - gap - fitH;
        return { top, maxHeight: fitH, rect: { left, top, width: popW, height: fitH }, fits: false };
      }
      const maxTop = Math.max(minTop, maxBottom - popH);
      const top = clamp(refTop - gap - popH, minTop, maxTop);
      const maxHeight = Math.max(40, Math.min(availH, maxBottom - top));
      return { top, maxHeight, rect: { left, top, width: popW, height: Math.min(popH, maxHeight) }, fits: false };
    }
    if (spaceBelow >= popH) {
      const top = refBottom + gap;
      return { top, maxHeight: Math.min(availH, maxBottom - top), rect: { left, top, width: popW, height: popH }, fits: true };
    }
    if (spaceBelow >= 80) {
      const top = clamp(refBottom + gap, minTop, Math.max(minTop, maxBottom - 40));
      const maxHeight = Math.max(40, Math.min(availH, maxBottom - top));
      return { top, maxHeight, rect: { left, top, width: popW, height: Math.min(popH, maxHeight) }, fits: false };
    }
    const maxTop = Math.max(minTop, maxBottom - popH);
    const top = clamp(refBottom + gap, minTop, maxTop);
    const maxHeight = Math.max(40, Math.min(availH, maxBottom - top));
    return { top, maxHeight, rect: { left, top, width: popW, height: Math.min(popH, maxHeight) }, fits: false };
  };

  if (selectionBox) {
    const barRect: Rect = bar ?? anchor;
    const itemRect: Rect = {
      left: selectionBox[0],
      top: selectionBox[1],
      width: selectionBox[2],
      height: selectionBox[3],
    };
    const itemCenterY = itemRect.top + itemRect.height / 2;
    const barCenterY = barRect.top + barRect.height / 2;
    const preferred: 'above' | 'below' = itemCenterY >= barCenterY ? 'above' : 'below';

    // Match ref_core::panels::selection::adjust_popover_layout_in. Try above/below the bar
    // first; when neither side has at least ADJUST_POPOVER_MIN_HEIGHT clear of the image,
    // place the panel beside the image on the side with more room and full window height.
    if (keepClearOfSelection) {
      const minH = Math.min(ADJUST_POPOVER_MIN_HEIGHT, availH);
      const prefH = Math.min(availH, Math.max(minH, popH));
      const topEdge = refTop - gap;
      const bottomEdge = refBottom + gap;
      let above = spaceAbove;
      let below = spaceBelow;
      const itemBottom = itemRect.top + itemRect.height;
      if (left < itemRect.left + itemRect.width && left + popW > itemRect.left) {
        if (itemRect.top < topEdge && itemBottom > minTop) above = Math.min(above, topEdge - itemBottom);
        if (itemBottom > bottomEdge && itemRect.top < maxBottom) below = Math.min(below, itemRect.top - bottomEdge);
      }
      above = Math.max(0, above);
      below = Math.max(0, below);
      if (above >= minH || below >= minH) {
        const side = above === below ? preferred : above > below ? 'above' : 'below';
        const room = side === 'above' ? above : below;
        const usedH = Math.min(popH, room);
        return {
          left,
          top: side === 'above' ? Math.max(minTop, topEdge - usedH) : bottomEdge,
          maxHeight: room,
          side,
        };
      }
      const leftRoom = Math.max(0, itemRect.left - gap - minLeft);
      const rightRoom = Math.max(0, maxRight - (itemRect.left + itemRect.width + gap));
      const besideLeft =
        rightRoom >= leftRoom
          ? clamp(itemRect.left + itemRect.width + gap, minLeft, maxRight - popW)
          : clamp(itemRect.left - gap - popW, minLeft, maxRight - popW);
      const overlapsBarX = besideLeft < barRect.left + barRect.width && besideLeft + popW > barRect.left;
      let top: number;
      let maxHeight: number;
      if (overlapsBarX) {
        const belowBarH = Math.max(0, maxBottom - bottomEdge);
        const aboveBarH = Math.max(0, topEdge - minTop);
        if (belowBarH >= prefH || (belowBarH >= aboveBarH && belowBarH >= minH)) {
          top = bottomEdge;
          maxHeight = belowBarH;
        } else if (aboveBarH >= minH) {
          top = Math.max(minTop, topEdge - Math.min(popH, aboveBarH));
          maxHeight = aboveBarH;
        } else {
          top = minTop;
          maxHeight = availH;
        }
      } else {
        top = clamp(itemRect.top, minTop, Math.max(minTop, maxBottom - prefH));
        maxHeight = Math.min(availH, Math.max(minH, maxBottom - top));
      }
      return {
        left: besideLeft,
        top,
        maxHeight: Math.max(minH, maxHeight),
        side: 'beside',
      };
    }

    const other: 'above' | 'below' = preferred === 'above' ? 'below' : 'above';

    const cp = candidate(preferred);
    const co = candidate(other);
    const spBar = overlapArea(cp.rect, barRect);
    const soBar = overlapArea(co.rect, barRect);
    const spItem = overlapArea(cp.rect, itemRect);
    const soItem = overlapArea(co.rect, itemRect);

    const pickOther =
      soBar < spBar ||
      (soBar === spBar && soItem < spItem) ||
      (soBar === spBar && soItem === spItem && !cp.fits && co.fits);

    const chosen = pickOther ? co : cp;
    return {
      left,
      top: chosen.top,
      maxHeight: Math.max(40, Math.min(availH, chosen.maxHeight)),
      side: pickOther ? other : preferred,
    };
  }

  const first: 'above' | 'below' = preferAbove ? 'above' : 'below';
  const second: 'above' | 'below' = first === 'above' ? 'below' : 'above';
  const cFirst = candidate(first);
  const cSecond = candidate(second);

  if (cFirst.fits) {
    return { left, top: cFirst.top, maxHeight: cFirst.maxHeight, side: first };
  }
  if (cSecond.fits) {
    return { left, top: cSecond.top, maxHeight: cSecond.maxHeight, side: second };
  }
  const firstSpace = first === 'above' ? spaceAbove : spaceBelow;
  const secondSpace = second === 'above' ? spaceAbove : spaceBelow;
  if (firstSpace >= secondSpace && firstSpace >= 80) {
    return { left, top: cFirst.top, maxHeight: cFirst.maxHeight, side: first };
  }
  if (secondSpace >= 80) {
    return { left, top: cSecond.top, maxHeight: cSecond.maxHeight, side: second };
  }
  return { left, top: minTop, maxHeight: availH, side: first };
}

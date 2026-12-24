export interface SubmenuPlacementInput {
  /** Left edge of the parent menu surface in viewport coordinates. */
  parentLeft: number;
  /** Width of the parent menu surface. */
  parentWidth: number;
  /** Top edge of the hovered trigger row in viewport coordinates. */
  rowTop: number;
  /** Offset from the submenu surface top to its first menu item (padding + border + optional section header). */
  firstItemOffset: number;
  /** Measured width of the submenu surface. */
  subWidth: number;
  /** Measured (natural) height of the submenu surface. */
  subHeight: number;
  /** Safe viewport bounds. */
  minLeft: number;
  maxRight: number;
  minTop: number;
  maxBottom: number;
  /** Horizontal gap between the parent menu and the submenu. */
  gap: number;
  /** Preferred side of the parent menu when both sides fit. */
  preferredSide?: 'left' | 'right';
  /** Minimum height when scrolling a very tall submenu. */
  minHeight?: number;
}

export interface SubmenuPlacement {
  left: number;
  top: number;
  maxHeight: number;
  flipped: boolean;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), Math.max(min, max));
}

/**
 * Place a cascading submenu beside its parent menu:
 * - Lines the submenu's first item up with the hovered row (`rowTop - firstItemOffset`).
 * - Shifts UP just enough if it would overflow `maxBottom`, never down (except clamping to `minTop`).
 * - Tries the preferred side first and flips if needed.
 */
export function placeSubmenu(input: SubmenuPlacementInput): SubmenuPlacement {
  const {
    parentLeft,
    parentWidth,
    rowTop,
    firstItemOffset,
    subWidth,
    subHeight,
    minLeft,
    maxRight,
    minTop,
    maxBottom,
    gap,
    preferredSide = 'right',
    minHeight = 78,
  } = input;

  const right = parentLeft + parentWidth + gap;
  const leftSpace = parentLeft - gap - minLeft;
  const rightSpace = maxRight - right;
  const flipped = preferredSide === 'left'
    ? leftSpace >= subWidth || rightSpace < subWidth
    : rightSpace < subWidth;
  const rawLeft = flipped ? parentLeft - subWidth - gap : right;
  const left = clamp(rawLeft, minLeft, maxRight - subWidth);

  const availH = Math.max(minHeight, maxBottom - minTop);
  const usedH = Math.min(subHeight, availH);
  const desiredTop = rowTop - firstItemOffset;
  const maxTop = Math.max(minTop, maxBottom - usedH);
  // Shift up only when overflowing the bottom edge; never push below desiredTop unless above minTop.
  const top = clamp(Math.min(desiredTop, maxTop), minTop, maxTop);
  const maxHeight = Math.max(minHeight, maxBottom - top);

  return {
    left: Math.round(left),
    top: Math.round(top),
    maxHeight: Math.floor(maxHeight),
    flipped,
  };
}

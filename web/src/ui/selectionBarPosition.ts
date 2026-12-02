export const SELECTION_TOOL_GAP = 40;
export const PANEL_MARGIN = 14;
export const TOPBAR_CLEARANCE = 64;

export interface SafeInsets {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export interface SelectionBarInput {
  box: [number, number, number, number] | null;
  topLabelLift: number;
  barSize: [number, number];
  viewportWidth: number;
  viewportHeight: number;
  safeInsets: SafeInsets;
  dockStacked: boolean;
  editing: boolean;
  /** Optional explicit edit-session key (item anchor + camera); falls back to `[sx, sy]` when absent. */
  editKey?: string | null;
}

export interface SelectionBarPin {
  key: string;
  barSize: [number, number];
  viewportWidth: number;
  viewportHeight: number;
  safeTop: number;
  safeRight: number;
  safeBottom: number;
  safeLeft: number;
  dockStacked: boolean;
  pos: { left: number; top: number };
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), Math.max(min, max));
}

/**
 * Compute the selection toolbar's home position (`left`, `top`), keeping a bar that had to fall
 * back below the item pinned throughout the active text-editing session so growing lines never
 * push it downward or flip it back above.
 *
 * The pin releases when editing ends, the selection's anchor moves (pan/zoom/new item), the
 * measured toolbar size changes, or the viewport / safe insets change.
 */
export function placeSelectionBar(
  input: SelectionBarInput,
  prevPin: SelectionBarPin | null,
): { pos: { left: number; top: number }; pin: SelectionBarPin | null } {
  const [barW, barH] = input.barSize;
  const minLeft = input.safeInsets.left + PANEL_MARGIN;
  const maxLeft = Math.max(minLeft, input.viewportWidth - input.safeInsets.right - PANEL_MARGIN - barW);
  const minTop = input.safeInsets.top + TOPBAR_CLEARANCE;
  const bottomClear = input.dockStacked ? 128 : 72;
  const maxBottom = Math.max(minTop + barH, input.viewportHeight - input.safeInsets.bottom - bottomClear);
  const maxTop = Math.max(minTop, maxBottom - barH);

  const box = input.box;
  if (!box) {
    return {
      pos: {
        left: Math.round(clamp((input.viewportWidth - barW) / 2, minLeft, maxLeft)),
        top: Math.round(minTop),
      },
      pin: null,
    };
  }

  const [sx, sy, sw, sh] = box;
  const key = input.editKey ?? `${Math.round(sx * 100)},${Math.round(sy * 100)}`;
  if (
    input.editing &&
    prevPin !== null &&
    prevPin.key === key &&
    prevPin.barSize[0] === barW &&
    prevPin.barSize[1] === barH &&
    prevPin.viewportWidth === input.viewportWidth &&
    prevPin.viewportHeight === input.viewportHeight &&
    prevPin.safeTop === input.safeInsets.top &&
    prevPin.safeRight === input.safeInsets.right &&
    prevPin.safeBottom === input.safeInsets.bottom &&
    prevPin.safeLeft === input.safeInsets.left &&
    prevPin.dockStacked === input.dockStacked
  ) {
    return { pos: prevPin.pos, pin: prevPin };
  }

  const lift = Math.max(0, input.topLabelLift);
  const above = sy - lift - barH - SELECTION_TOOL_GAP;
  const below = sy + sh + SELECTION_TOOL_GAP;
  const wentBelow = above < minTop && below + barH <= maxBottom;
  const rawTop = wentBelow ? below : above;
  const rawLeft = sx + (sw - barW) / 2;
  const pos = {
    left: Math.round(clamp(rawLeft, minLeft, maxLeft)),
    top: Math.round(clamp(rawTop, minTop, maxTop)),
  };

  const pin: SelectionBarPin | null =
    input.editing && wentBelow
      ? {
          key,
          barSize: [barW, barH],
          viewportWidth: input.viewportWidth,
          viewportHeight: input.viewportHeight,
          safeTop: input.safeInsets.top,
          safeRight: input.safeInsets.right,
          safeBottom: input.safeInsets.bottom,
          safeLeft: input.safeInsets.left,
          dockStacked: input.dockStacked,
          pos,
        }
      : null;

  return { pos, pin };
}

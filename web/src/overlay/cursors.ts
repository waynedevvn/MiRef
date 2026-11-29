/**
 * Maps `ref_scene::overlay::cursor_name` values to CSS `cursor` values.
 *
 * Rotate cursors (`"rotate-0"`..`"rotate-345"`, 15° steps) are built as inline SVG data URLs
 * matching the desktop's Photoshop-style curved double-arrow geometry
 * (`spikes/gpui-native/src/platform/macos.rs` `sd_rotate_arrow`).
 */

const STANDARD_CURSORS = new Set([
  'default',
  'grab',
  'grabbing',
  'crosshair',
  'ew-resize',
  'ns-resize',
  'nwse-resize',
  'nesw-resize',
]);

const ROTATE_PREFIX = 'rotate-';
const ROTATE_CACHE = new Map<number, string>();

/** Quantise a degree angle to one of the 24 steps (`0, 15, ..., 345`). */
export function normalizeRotateStep(deg: number): number {
  if (!Number.isFinite(deg)) return 0;
  return (((Math.round(deg / 15) * 15) % 360) + 360) % 360;
}

/**
 * Build the 24x24 SVG markup for the curved double-arrow rotate cursor at `deg` degrees clockwise
 * from the top edge, matching desktop's `sd_rotate_arrow` (arc center y=19.2, R=8.4, ±40°).
 */
export function rotateCursorSvg(deg: number): string {
  const step = normalizeRotateStep(deg);
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">` +
    `<g transform="rotate(${step} 12 12)">` +
    `<path d="M6.60 12.77 A8.4 8.4 0 0 1 17.40 12.77" fill="none" stroke="#ffffff" stroke-width="4.2" stroke-linecap="round"/>` +
    `<polygon points="19.70,14.69 18.20,9.78 14.60,14.07" fill="#ffffff" stroke="#ffffff" stroke-width="2.2" stroke-linejoin="round"/>` +
    `<polygon points="4.30,14.69 5.80,9.78 9.40,14.07" fill="#ffffff" stroke="#ffffff" stroke-width="2.2" stroke-linejoin="round"/>` +
    `<path d="M6.60 12.77 A8.4 8.4 0 0 1 17.40 12.77" fill="none" stroke="#141414" stroke-width="1.9" stroke-linecap="round"/>` +
    `<polygon points="19.70,14.69 18.20,9.78 14.60,14.07" fill="#141414"/>` +
    `<polygon points="4.30,14.69 5.80,9.78 9.40,14.07" fill="#141414"/>` +
    `</g></svg>`
  );
}

/** Convert an `Overlay.cursor` name into a valid CSS `cursor` property value. */
export function cssCursor(name: string | null | undefined): string {
  if (!name) return 'default';
  if (STANDARD_CURSORS.has(name)) return name;
  if (name.startsWith(ROTATE_PREFIX)) {
    const raw = Number(name.slice(ROTATE_PREFIX.length));
    const step = normalizeRotateStep(raw);
    let cached = ROTATE_CACHE.get(step);
    if (!cached) {
      const encoded = encodeURIComponent(rotateCursorSvg(step));
      cached = `url("data:image/svg+xml,${encoded}") 12 12, default`;
      ROTATE_CACHE.set(step, cached);
    }
    return cached;
  }
  return 'default';
}

/**
 * Screen-space overlay primitives emitted by `ref_scene::overlay` (camelCase JSON).
 * Pure data types — geometry and colours are computed in Rust (`crates/ref-scene/src/overlay.rs`).
 */

export type LabelAnchor =
  | 'topLeft'
  | 'topCenter'
  | 'center'
  | 'bottomLeft'
  | 'bottomRight'
  | 'viewportBottomRight';

export type LabelStyle =
  | 'hud'
  | 'quietPill'
  | 'badge'
  | 'mediaBadge'
  | 'peerTag'
  | 'caption';

export interface RectPart {
  kind: 'rect';
  key: string;
  rect: [number, number, number, number];
  fill?: string;
  stroke?: string;
  strokeWidth: number;
  radius: number;
  dashed: boolean;
  /** Clockwise rotation in radians about the rect centre (absent = 0). */
  angle?: number;
}

export interface LinePart {
  kind: 'line';
  key: string;
  from: [number, number];
  to: [number, number];
  color: string;
  width: number;
  dashed: boolean;
}

export interface LabelPart {
  kind: 'label';
  key: string;
  at: [number, number];
  anchor: LabelAnchor;
  style: LabelStyle;
  text: string;
  secondary?: string;
  bg?: string;
  border?: string;
  color?: string;
  dot?: string;
  opacity: number;
}

export interface CursorPart {
  kind: 'cursor';
  key: string;
  at: [number, number];
  name: string;
  color: string;
  edge: string;
  ink: string;
  opacity: number;
}

export interface CaretPart {
  kind: 'caret';
  key: string;
  rect: [number, number, number, number];
  color: string;
  collapsed: boolean;
  /** Clockwise rotation in radians about the rect centre (absent = 0); `rect` stays the upright box. */
  angle?: number;
  /** Distance of the baseline below the top of `rect` (pivot of `slant`). */
  baseline?: number;
  /** Rightward lean in radians about the baseline for italic runs (absent = 0). */
  slant?: number;
}

export type OverlayPart = RectPart | LinePart | LabelPart | CursorPart | CaretPart;

export interface Overlay {
  cursor: string;
  selectionBox: [number, number, number, number] | null;
  topLabelLift: number;
  selectionEditKey?: string;
  contextMenuAt: [number, number] | null;
  parts: OverlayPart[];
}

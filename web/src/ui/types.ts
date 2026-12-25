// TypeScript mirrors of crates/ref-core/src/ui.rs (serde internally tagged, camelCase).

export type Tone = 'normal' | 'muted' | 'error';
export type TextStyle = 'captionWrap' | 'tabularValue' | 'code';
export type ButtonKind = 'surface' | 'ghost' | 'gold' | 'goldSoft' | 'dangerQuiet';
export type BrandKind = 'mark' | 'wordmark';
export type ToastTone = 'notice' | 'progress' | 'warn' | 'error';
export type TabStyle = 'page' | 'panel' | 'sidebar';

export type BadgeTone =
  | 'neutral'
  | 'gold'
  | 'live'
  | 'warn'
  | 'danger'
  | { peer: number };

export interface AvatarItem {
  id: string;
  initials: string;
  peerIndex: number;
  name: string;
  online: boolean | null;
  active: boolean;
  image?: string | null;
}

export interface Choice {
  value: string;
  label: string;
  icon: string | null;
}

export interface MinimapItem {
  rect: [number, number, number, number];
  fill?: string;
  round?: boolean;
  outline?: boolean;
}

export interface MinimapModel {
  width: number;
  height: number;
  items: MinimapItem[];
  viewport?: [number, number, number, number] | null;
}

export interface StackWidget {
  type: 'stack';
  gap: number;
}

export interface RowWidget {
  type: 'row';
  gap: number;
}

export interface GroupWidget {
  type: 'group';
  title: string;
}

export interface DialogWidget {
  type: 'dialog';
  title: string;
}

export interface TextWidget {
  type: 'text';
  text: string;
  tone: Tone;
}

export interface TextStyledWidget {
  type: 'textStyled';
  text: string;
  tone: Tone;
  style: TextStyle;
}

export interface ButtonWidget {
  type: 'button';
  label: string;
  icon: string | null;
  shortcut: string | null;
  selected: boolean;
  disabled: boolean;
  danger: boolean;
  swatch: string | null;
}

export interface ActionButtonWidget {
  type: 'actionButton';
  label: string;
  icon: string | null;
  shortcut: string | null;
  kind: ButtonKind;
  disabled: boolean;
}

export interface IconButtonWidget {
  type: 'iconButton';
  icon: string;
  tooltip: string;
  selected: boolean;
  disabled: boolean;
}

export interface StrokeRowWidget {
  type: 'strokeRow';
  label: string;
  /** Visible label next to the preview; empty for a width row. */
  text: string;
  /** Right-aligned value (`4 pt`) for width rows; empty when the row has none. */
  value: string;
  /** Rendered stroke thickness in row points, already capped by the core. */
  width: number;
  /** Preview length in points, including the stroke's insets. */
  length: number;
  /** Row-local polylines, already expanded by the core for the stroke style. */
  paths: [number, number][][];
  /** Filled discs for dot line ends, `[cx, cy, radius]`. */
  dots: [number, number, number][];
  height: number;
  /** Current stroke colour, empty for the theme ink. */
  color: string;
  selected: boolean;
  disabled: boolean;
}

/** The grip on a floating bar's left edge: drag to move, double-click to reset. */
export interface DragHandleWidget {
  type: 'dragHandle';
  tooltip: string;
}

export interface StrokeButtonWidget {
  type: 'strokeButton';
  label: string;
  text: string;
  width: number;
  length: number;
  paths: [number, number][][];
  dots: [number, number, number][];
  height: number;
  color: string;
  /** `→`, `←`, `↔`; a no-break space when the line has none but could (slot kept); empty when it cannot. */
  arrow: string;
  selected: boolean;
  disabled: boolean;
}

export type SwatchStyle = 'fill' | 'text';

export interface SwatchButtonWidget {
  type: 'swatchButton';
  label: string;
  /** Current colour, empty for the no-fill checker. */
  swatch: string;
  /** Visual presentation: filled rounded square (`fill`, default) or "A" with colour underline (`text`). */
  style?: SwatchStyle;
  selected: boolean;
  disabled: boolean;
}

export interface FieldWidget {
  type: 'field';
  label: string;
  value: string;
  placeholder: string;
  maxLen: number;
  error: string;
  disabled: boolean;
}

export interface IslandWidget {
  type: 'island';
  solid: boolean;
  gap: number;
}

export interface AvatarWidget {
  type: 'avatar';
  initials: string;
  peerIndex: number;
  medium: boolean;
  online: boolean | null;
  image?: string | null;
}

export interface AvatarStackWidget {
  type: 'avatarStack';
  members: AvatarItem[];
}

export interface BadgeWidget {
  type: 'badge';
  label: string;
  tone: BadgeTone;
  icon: string | null;
  dot: boolean;
}

export interface SliderWidget {
  type: 'slider';
  label: string;
  value: number;
  min: number;
  max: number;
  display: string;
  disabled: boolean;
}

export interface TooltipWidget {
  type: 'tooltip';
  text: string;
  shortcut: string | null;
}

export interface ToastWidget {
  type: 'toast';
  title: string;
  body: string;
  tone: ToastTone;
  dismissible: boolean;
}

export interface BrandWidget {
  type: 'brand';
  kind: BrandKind;
}

export interface SpacerWidget {
  type: 'spacer';
}

export interface DividerWidget {
  type: 'divider';
}

export interface PopoverWidget {
  type: 'popover';
  trigger: UiNode;
  open: boolean;
  /** Panel width in px; absent keeps the default menu width. */
  width?: number;
}

export function isPopoverWidget(widget: Widget): widget is PopoverWidget {
  return (
    widget.type === 'popover' &&
    typeof widget.open === 'boolean' &&
    typeof widget.trigger === 'object' &&
    widget.trigger !== null
  );
}

export interface MenuWidget {
  type: 'menu';
}

export interface TabsWidget {
  type: 'tabs';
  options: Choice[];
  value: string;
  style: TabStyle;
}

export interface BoardMarkWidget {
  type: 'boardMark';
  state: 'opening' | 'locked' | 'waiting' | 'problem' | 'ended';
}

export interface ProgressWidget {
  type: 'progress';
  /** 0 to 100; null while the size is not known. */
  percent: number | null;
}

export interface KbdWidget {
  type: 'kbd';
  keys: string;
  boxed: boolean;
}

export interface StepperWidget {
  type: 'stepper';
  label: string;
  value: string;
  canDecrease: boolean;
  canIncrease: boolean;
  /** Preset values listed under the number; absent or empty: the number is plain text. */
  options?: Choice[];
}

export interface GridWidget {
  type: 'grid';
  minWidth: number;
  maxRows?: number;
}

export interface ToggleWidget {
  type: 'toggle';
  label: string;
  value: boolean;
  disabled: boolean;
}

export interface SegmentedWidget {
  type: 'segmented';
  label: string;
  options: Choice[];
  value: string;
  /** Draw the label caption above the control; false keeps it as the accessible name. */
  showLabel: boolean;
}

export interface SelectWidget {
  type: 'select';
  label: string;
  options: Choice[];
  value: string;
}

/** `ref_core::color::Spectrum`: HSV state of a full colour picker. Colours are `0xRRGGBBAA`. */
export interface Spectrum {
  hue: number;
  sat: number;
  val: number;
  hueRgba: number;
  currentRgba: number;
  rgb: [number, number, number];
}

export interface ColorsWidget {
  type: 'colors';
  label: string;
  compact?: boolean;
  swatches: Choice[];
  value: string;
  clearable: boolean;
  hexInput: boolean;
  spectrum: Spectrum | null;
  error: string;
}

export interface CardWidget {
  type: 'card';
  title: string;
  subtitle: string;
  selected: boolean;
}

export interface DockWidget {
  type: 'dock';
  vertical: boolean;
}

export interface ThumbnailCardWidget {
  type: 'thumbnailCard';
  title: string;
  subtitle: string;
  badge: string | null;
  badgeLive: boolean;
  previewColor: string | null;
  pinned: boolean;
  selected: boolean;
}

export interface CustomWidget {
  type: 'custom';
  kind: string;
  data: string;
}

export interface UnknownWidget {
  type: string;
  [key: string]: unknown;
}

export type KnownWidget =
  | StackWidget
  | RowWidget
  | GroupWidget
  | DialogWidget
  | TextWidget
  | TextStyledWidget
  | ButtonWidget
  | ActionButtonWidget
  | IconButtonWidget
  | StrokeRowWidget
  | StrokeButtonWidget
  | DragHandleWidget
  | SwatchButtonWidget
  | FieldWidget
  | IslandWidget
  | AvatarWidget
  | AvatarStackWidget
  | BadgeWidget
  | SliderWidget
  | TooltipWidget
  | ToastWidget
  | BrandWidget
  | DividerWidget
  | SpacerWidget
  | PopoverWidget
  | MenuWidget
  | TabsWidget
  | BoardMarkWidget
  | ProgressWidget
  | KbdWidget
  | StepperWidget
  | GridWidget
  | ToggleWidget
  | SegmentedWidget
  | SelectWidget
  | ColorsWidget
  | CardWidget
  | DockWidget
  | ThumbnailCardWidget
  | CustomWidget;

export type Widget = KnownWidget | UnknownWidget;

export interface UiNode {
  id: string;
  widget: Widget;
  children: UiNode[];
  /** Optional trigger row id this node (e.g. `ctx:submenu`) is anchored to. */
  anchor?: string;
}

/**
 * JS encoding of `ref_core::ui::Value` passed to `App.ui(panel, id, value)`:
 * - `null` -> `Value::Click`
 * - `{ type: 'doubleClick' }` -> `Value::DoubleClick`
 * - `boolean` -> `Value::Bool(b)`
 * - `string` -> `Value::Text(s)`
 * - `number` -> `Value::Number(n)`
 * - `[number, number]` -> `Value::Point(x, y)`
 */
export type UiValue =
  | null
  | { type: 'doubleClick' }
  | boolean
  | string
  | number
  | [number, number];

export const LIVE_FIELD_IDS = new Set([
  'library:search',
  'shortcuts:filter',
  'layers:search',
  'versions:name',
  'import-media:url-input',
  'share:invite-email',
  'share:password:input',
  'share:domain:input',
  'share:rlink:view:password',
  'share:rlink:comment:password',
  'share:rlink:edit:password',
  'share:transfer:email',
  'lan:join-link',
  'sel:attach-link:url',
  'palette:query',
]);

export function fieldIsLive(id: string): boolean {
  return LIVE_FIELD_IDS.has(id);
}

//! Pure pointer and wheel gesture state machine ported from Studio's scene.
use crate::camera::Camera;
use crate::nav::{Act, MouseAction};
use crate::resize;
use crate::select::{self, Handle, Marquee, RotateEdge};
use crate::tool::{DrawMode, SelectMode, Tool};
use crate::transform;
use ref_editor::{CropShape, Group, Kind, Node};
use std::collections::{BTreeMap, HashSet};

/// Mouse button associated with a pointer event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    /// Primary button.
    Left,
    /// Middle wheel button.
    Middle,
    /// Secondary button.
    Right,
    /// Back (Mouse 4) or other extra button (pen barrel buttons often arrive as these).
    Aux,
    /// Forward (Mouse 5) extra button.
    Aux2,
}

/// Normalized pointer input in screen coordinates.
#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    /// Pointer position in screen pixels.
    pub at: [f64; 2],
    /// Mouse button for press and release events.
    pub button: Button,
    /// Shift modifier state.
    pub shift: bool,
    /// Alt or Option modifier state.
    pub alt: bool,
    /// Command modifier state.
    pub cmd: bool,
    /// Control modifier state.
    pub ctrl: bool,
    /// Multi-click count reported by the shell.
    pub clicks: u32,
    /// Whether the Space key is currently held.
    pub space: bool,
    /// Letter held for a PureRef "Left MB + key" control (see [`HeldKeys`]), lowercase.
    pub held: Option<char>,
    /// Normalized pen pressure, with 0.5 used when the shell has no pressure reading.
    pub pressure: Option<f32>,
}

/// Tracks the letter held for PureRef 2.1 "Left MB + key" controls: V pans a crop (⇧V zooms inside a crop),
/// Z zooms the camera, S probes and copies the colour under the pointer, C crops a selection, and D reads out
/// source image coordinates. Shells feed key and focus events and copy [`HeldKeys::get`] into [`Pointer::held`].
/// A held letter survives several drags; a missed key-up is healed by cancel, blur or focus loss.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldKeys {
    letter: Option<char>,
}

impl HeldKeys {
    /// Letters that act while held during a left drag.
    pub const LETTERS: [char; 5] = ['c', 'd', 's', 'v', 'z'];

    /// Record a key press; returns whether the key is a tracked held letter.
    pub fn key_down(&mut self, key: &str) -> bool {
        let letter = held_letter(key);
        if letter.is_some() {
            self.letter = letter;
        }
        letter.is_some()
    }

    /// Record a key release; only the held letter itself clears it.
    /// Returns the letter that was cleared, if any.
    pub fn key_up(&mut self, key: &str) -> Option<char> {
        if let Some(ch) = held_letter(key)
            && Some(ch) == self.letter
        {
            self.letter = None;
            return Some(ch);
        }
        None
    }

    /// Forget the held letter (pointer cancel, modal open, window blur or focus loss).
    pub fn clear(&mut self) {
        self.letter = None;
    }

    /// The letter currently held, if any.
    pub fn get(&self) -> Option<char> {
        self.letter
    }
}

fn held_letter(key: &str) -> Option<char> {
    let mut chars = key.chars();
    let c = chars.next()?.to_ascii_lowercase();
    (chars.next().is_none() && HeldKeys::LETTERS.contains(&c)).then_some(c)
}

impl Pointer {
    fn pressure(&self) -> f32 {
        self.pressure.filter(|p| p.is_finite()).unwrap_or(0.5).clamp(0.0, 1.0)
    }
}

/// Normalized wheel scroll input in screen coordinates.
#[derive(Clone, Copy, Debug)]
pub struct Wheel {
    /// Cursor position in screen pixels.
    pub at: [f64; 2],
    /// Horizontal scroll delta.
    pub dx: f64,
    /// Vertical scroll delta.
    pub dy: f64,
    /// Control (or Cmd on macOS) or pinch-zoom modifier state: turns any scroll into zoom.
    pub ctrl: bool,
    /// Shift modifier state (`Shift + Wheel` pans instead of zooming).
    pub shift: bool,
    /// Alt or Option modifier state (`Alt + Wheel` scales an image inside its crop frame).
    pub alt: bool,
    /// Whether deltas are expressed in line units rather than pixels.
    pub lines: bool,
    /// Continuous pixel deltas from a trackpad or Magic Mouse (macOS `hasPreciseScrollingDeltas`,
    /// momentum included). They always pan, like every macOS app; only Ctrl/Cmd turns them into zoom.
    /// The "Mouse wheel" setting applies to notched wheels only.
    pub precise: bool,
}

/// Read-only board and viewport snapshot passed into gesture handlers.
pub struct Ctx<'a> {
    /// Current board items in draw order.
    pub items: &'a [&'a Node],
    /// Members of the selected outermost group outside the current view, for group transforms.
    pub unshown_group_members: &'a [&'a Node],
    /// Items protected from erasure by committed locked connectors, including hidden ones.
    pub erase_pinned: HashSet<&'a str>,
    /// Board group hierarchy map (group ID -> name and optional parent).
    pub groups: &'a BTreeMap<String, Group>,
    /// Group background fills in draw order; an exposed one is a target for its whole group.
    pub group_fills: &'a [crate::group_fill::FillRect],
    /// Currently selected item identifiers.
    pub selection: &'a [String],
    /// Current camera transform.
    pub camera: Camera,
    /// Active toolbar tool.
    pub tool: Tool,
    /// Active shape sub-tool when `tool` is `Tool::Rectangle` or `Tool::Ellipse`.
    pub shape_tool: crate::tool::ShapeTool,
    /// Active drawing mode.
    pub draw_mode: DrawMode,
    /// Whether a draw session is active (bounded shapes drag-draw instead of stamping).
    pub draw_session: bool,
    /// Active board marquee mode.
    pub select_mode: SelectMode,
    /// Shape to draw while in image crop mode.
    pub crop_shape: CropShape,
    /// Remembered per-tool style defaults keyed by tool slot.
    pub tool_defaults: &'a BTreeMap<String, crate::tool::ToolStyleDefaults>,
    /// Per-board remembered text background fill (`#rrggbb` or `"transparent"`), if set on this board.
    pub board_text_fill: Option<&'a str>,
    /// Desktop canvas-first chrome: PureRef group click semantics (a member click selects the member alone).
    /// The web viewer keeps the older rule (a grouped item selects its whole outermost group).
    pub canvas_first: bool,
    /// Whether camera navigation is locked.
    pub canvas_locked: bool,
    /// Whether image crop handles are active.
    pub crop_mode: bool,
    /// Whether an inline text editor is currently open.
    pub editing_text: bool,
    /// Active freehand pen stroke colour (`#rrggbb`).
    pub pen_color: &'a str,
    /// Active freehand pen stroke width in pixels.
    pub pen_width: f64,
    /// Navigation preset and zoom direction.
    pub nav: crate::nav::Nav,
    /// Viewer without edit rights: a primary drag pans and never selects, moves or marquees
    /// (unless `drag_copy` is set and the press hits a selectable item, which arms `DragCopyOnly`).
    pub read_only: bool,
    /// Whether cross-board drag-copy is allowed on this board (desktop tabs enabled and copy permitted).
    /// When true, dragging selectable items on a `read_only` board or locked items arms a non-mutating
    /// `State::DragCopyOnly` gesture while preserving empty-space viewer pan and unlocked moves.
    pub drag_copy: bool,
    /// Whether the active pointer is coarse (touch). Used by E2 for touch gesture rules (spec 6.8).
    pub coarse: bool,
    /// User mouse-button re-bindings (`mouseBindings`); empty keeps the navigation preset in charge.
    pub mouse: &'a crate::nav::MouseBindings,
    /// Platform `mod` mouse bindings resolve for (⌘ on macOS, Ctrl elsewhere).
    pub platform: crate::Platform,
    /// Hit-radius scale from `gizmoHandleSize` (1.0 default; 0 when `gizmoEnabled` is off).
    pub handle_scale: f64,
}

/// Read-only snapshot of an active canvas item drag (`State::Move` or `State::DragCopyOnly`)
/// used by desktop shells to hand off a drag into a cross-board copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemDragInfo {
    /// Logical screen position where the pointer pressed down (grab point).
    pub start_screen: [f64; 2],
    /// Whether pointer travel has crossed the drag-slop threshold.
    pub past_slop: bool,
    /// `true` for `State::DragCopyOnly` (`read_only` board or locked selection), `false` for `State::Move`.
    pub copy_only: bool,
}

/// Pure effects produced by a pointer gesture step.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Updated camera transform.
    Camera(Camera),
    /// Updated selection identifiers.
    Select(Vec<String>),
    /// Live preview nodes, or empty to clear preview.
    Preview(Vec<Node>),
    /// The live ink overlay changed.
    LiveInk,
    /// Final modified nodes to commit as one undo step.
    Commit(Vec<Node>),
    /// Current marquee box in world coordinates (`[x, y, w, h]`), or `None` to hide.
    Marquee(Option<[f64; 4]>),
    /// Current shaped board marquee in world coordinates.
    ShapedMarquee(Option<Marquee>),
    /// Current crop draft outline in world coordinates.
    CropOutline(Option<Marquee>),
    /// Begin editing the named text or note item.
    BeginEdit(String),
    /// Open the media player (or embed URL) for the named media item.
    OpenPlayer(String),
    /// Show the named image full-screen (read-only viewer double click / double tap).
    OpenImage(String),
    /// Double-click on an image, GIF, video or frame: zoom the view onto it, or back to the view before.
    FocusToggle(String),
    /// Double-click on a group's frame/empty area: zoom the view onto the whole group, or back to the view before.
    FocusGroup(String),
    /// Place a new item at the given world coordinates.
    Place([f64; 2]),
    /// Ask the core to sample a colour under the screen pointer.
    /// The second field is the mode: 0 copy only, 1 (Shift) drop a chip, 2 (Alt) recolour selection or drop a swatch,
    /// 3 (held S) live colour probe updating the pointer HUD without copying until release.
    PickPixel([f64; 2], u8),
    /// Finish a held-S colour probe, copying the last sampled hex once and clearing the HUD.
    FinishColorProbe,
    /// Open the context menu at the given screen coordinates (emitted by E2 on touch hold-then-release).
    ContextMenu([f64; 2]),
    /// Show the one-time hint when pressing on empty canvas with the Connector tool.
    ConnectorHint,
    /// The eraser was released over these strokes: clear the preview and delete them in one step.
    Erase(Vec<String>),
}

/// Screen-pixel movement threshold distinguishing a coarse touch tap or hold-lift from a drag.
const TOUCH_DRAG_PX: f64 = 4.0;
/// Mouse travel (screen px) before a press on an item becomes a move. A click that jitters a pixel
/// used to start a move: the bars hid, the dock dimmed and the X/Y readout showed for a few frames
/// (a flash on every selection change, 26/11), and the release committed a 1 px nudge.
const MOUSE_DRAG_PX: f64 = 3.0;
/// Screen-pixel drag threshold past which an ⌥⇧ flip drag mirrors the selection on its dominant axis.
const FLIP_DRAG_PX: f64 = 24.0;
/// Horizontal screen pixels corresponding to a full `1.0` opacity change during an ⌥⇧⌘ drag.
const OPACITY_DRAG_PX: f64 = 200.0;
/// Cubic subdivision can produce up to four points per sampled span.
const MAX_POINTER_SAMPLES: usize = 4096;

/// Kind of selection modifier drag (`⌥⇧`, `⌥⇧⌘`, `⌥⌘`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModDragKind {
    /// Mirror on the dominant drag axis once travel exceeds [`FLIP_DRAG_PX`].
    Flip,
    /// Adjust opacity by horizontal drag distance (`dx / 200 px`).
    Opacity,
    /// Uniformly scale the selection about its centre (`nav::drag_zoom_factor`).
    Scale,
}

/// What a coarse-pointer tap (release without dragging) selects or clears.
pub(crate) enum TapTarget {
    Empty,
    Item { id: String, group_ids: Vec<String> },
}

pub(crate) enum TransformTarget {
    Item(Node),
    /// `member_frame`: `frame` is a filled group's background rect (members plus [`crate::group_fill::PAD`]
    /// and nested padding) and this is the frame of the members that background was drawn from, so a resize
    /// drag maps from one onto the other. `None` when `frame` is already the members' frame.
    /// `extents`: the drawn extent of each visible member with its per-level padding, so a side handle
    /// solves the background's own piecewise-linear extent (empty when no fill is drawn).
    Group { frame: Node, members: Vec<Node>, member_frame: Option<Node>, extents: Vec<resize::GroupExtent> },
}

impl TransformTarget {
    pub(crate) fn frame(&self) -> &Node {
        match self {
            Self::Item(item) => item,
            Self::Group { frame, .. } => frame,
        }
    }

    /// Handle resize; `⌥` held during the drag scales about the centre, `⇧⌥` each item about its own.
    /// Uses PureRef's two-mode plain text resize rule when `canvas_first` is enabled.
    fn resize(
        &self,
        handle: Handle,
        start: [f64; 2],
        end: [f64; 2],
        p: &Pointer,
        zoom: f64,
        canvas_first: bool,
        editing_text: bool,
    ) -> Vec<Node> {
        let pivot = resize::Pivot::from_mods(p.shift, p.alt);
        match self {
            Self::Item(item) => vec![resize::resize_for_with_pivot(
                item,
                handle,
                start,
                end,
                p.shift,
                pivot,
                canvas_first,
                editing_text,
            )],
            Self::Group { frame, members, member_frame, extents } => {
                if let Some(member_frame) = member_frame {
                    // The handles sit on the background; a side drag solves its own extent from the
                    // members' drawn bounds and the real group tree, so the dragged edge lands on the
                    // pointer with the padding (nested included) staying constant on both sides.
                    resize::resize_filled_group_with_pivot(member_frame, members, extents, handle, start, end, zoom, pivot)
                } else {
                    resize::resize_group_with_pivot(frame, members, handle, start, end, zoom, pivot)
                }
            }
        }
    }

    /// Rotate to `rotation`; with `each` (`⇧⌥`) every group member turns about its own centre.
    fn rotate(&self, rotation: f64, each: bool) -> Vec<Node> {
        match self {
            Self::Item(item) => {
                let mut next = item.clone();
                next.rotation = rotation;
                vec![next]
            }
            Self::Group { frame, members, .. } if each => {
                let delta = rotation - frame.rotation;
                members.iter().map(|item| transform::rotate_about(item, transform::center(item), delta)).collect()
            }
            Self::Group { frame, members, .. } => {
                let pivot = transform::center(frame);
                members.iter().map(|item| transform::rotate_about(item, pivot, rotation)).collect()
            }
        }
    }

    fn originals(&self) -> &[Node] {
        match self {
            Self::Item(item) => std::slice::from_ref(item),
            Self::Group { members, .. } => members,
        }
    }
}

#[derive(Default)]
pub(crate) enum State {
    #[default]
    Idle,
    Pan {
        start: [f64; 2],
        camera: Camera,
        coarse_tap: Option<TapTarget>,
        dragged: bool,
    },
    Zoom {
        start: [f64; 2],
        camera: Camera,
    },
    Move {
        start: [f64; 2],
        start_screen: [f64; 2],
        originals: Vec<Node>,
        had_preview: bool,
        coarse: bool,
        held_at: Option<[f64; 2]>,
    },
    /// Non-mutating item drag on a `read_only` board (with copy permission) or over locked items.
    /// Tracks drag slop for cross-board copy hand-off without ever emitting `Preview` or `Commit`.
    DragCopyOnly {
        start_screen: [f64; 2],
        dragged: bool,
    },
    Resize {
        target: TransformTarget,
        handle: Handle,
        start: [f64; 2],
        had_preview: bool,
    },
    ParamHandle {
        original: Node,
        kind: crate::markup::ParamHandleKind,
        start: [f64; 2],
        had_preview: bool,
    },
    Rotate {
        target: TransformTarget,
        edge: RotateEdge,
        start_angle: f64,
        rotation: f64,
        pointer: [f64; 2],
        had_preview: bool,
        /// Press point of a body (⌘-drag) rotate, which waits out the click slop; `None` for edge rotates.
        start_screen: Option<[f64; 2]>,
    },
    Crop { original: Node, edge: usize, start: [f64; 2], had_preview: bool },
    /// A re-bound Continuous select / deselect button is held: items under the pointer join (`add`) or
    /// leave the selection as it passes over them.
    ContinuousSelect { add: bool },
    /// The source follows the drag behind a fixed crop window.
    CropPan { original: Node, start: [f64; 2], last_world: [f64; 2], had_preview: bool },
    /// Vertical drag scales the image inside its fixed crop window (held `⇧V`).
    CropZoom {
        original: Node,
        start_screen: [f64; 2],
        anchor_world: [f64; 2],
        last_screen: [f64; 2],
        had_preview: bool,
    },
    /// Live colour readout under the pointer while holding `S`; copies hex on release.
    ColorProbe { at: [f64; 2] },
    /// Live read-only source pixel coordinate readout while holding `D`.
    CoordProbe { item_id: String, at: [f64; 2], world: [f64; 2] },
    /// Modifier drag on the selection (`⌥⇧` flip, `⌥⇧⌘` opacity, `⌥⌘` scale).
    ModDrag {
        kind: ModDragKind,
        originals: Vec<Node>,
        frame: Option<Node>,
        start_screen: [f64; 2],
        pointer: [f64; 2],
        opacity_pct: Option<u8>,
        had_preview: bool,
    },
    /// `line`: Shift was held while drawing, so the stroke is a straight start-to-end line.
    Create {
        tool: Tool,
        start: [f64; 2],
        end: [f64; 2],
        /// Raw pointer samples retained for `DrawMode::Sketch` shape recognition.
        sketch_points: Vec<[f64; 2]>,
        /// Incremental freehand smoother shared by live preview and commit.
        smoother: Option<crate::sketch::IncrementalSmoother>,
        ink: Option<Box<crate::ink::InkBuilder>>,
        /// Last freehand preview, updated from the smoother's settled prefix onwards.
        preview: Option<FreehandPreview>,
        last_pressure: f32,
        line: bool,
        /// Camera zoom at pointer-down: fixes the stroke's world width across preview and commit.
        zoom: f64,
    },
    /// Dragging the eraser. `hit` holds the strokes marked so far, as they were when first touched.
    Erase {
        last: [f64; 2],
        hit: Vec<Node>,
        cache: select::EraseCache,
    },
    /// Dragging from an item to another item with the Connector tool.
    Connect {
        start_id: String,
        current: [f64; 2],
        hover_id: Option<String>,
        had_preview: bool,
    },
    /// Dragging one endpoint handle of an existing connector to re-attach it to another item.
    Reconnect {
        original: Node,
        end: select::ConnectorEnd,
        fixed_id: Option<String>,
        current: [f64; 2],
        hover_id: Option<String>,
        had_preview: bool,
    },
    CropRegion {
        original: Node,
        shape: CropShape,
        start_screen: [f64; 2],
        points: Vec<[f64; 2]>,
        from_held: bool,
    },
    Marquee {
        start_screen: [f64; 2],
        held_at: Option<[f64; 2]>,
        dragged: bool,
        mode: SelectMode,
        points: Vec<[f64; 2]>,
        /// Selection when the press happened: what Shift adds to while the marquee selects live.
        base: Vec<String>,
    },
}

/// Transient preview ID used while dragging a freehand drawing or connector before commit.
pub(crate) const PREVIEW_CREATE_ID: &str = "__preview_create";

#[derive(Clone, Debug)]
enum PendingFocus {
    Item(String),
    Group { root: String, members: Option<Vec<String>> },
}

/// Settings the gesture recognizer follows; [`Gesture::sync_settings`] copies them from the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GestureOpts {
    /// `dragIntoGroups` (#146): an ungrouped item dropped inside a group's frame joins that group.
    pub drag_into_groups: bool,
    /// `doubleClickEmptyToOpen` (#114): a double-click on the empty canvas asks to open a file.
    pub double_click_empty_to_open: bool,
}

impl Default for GestureOpts {
    fn default() -> Self {
        Self { drag_into_groups: true, double_click_empty_to_open: false }
    }
}

/// Stateful pointer gesture recognizer for pan, move, resize, and marquee.
#[derive(Default)]
pub struct Gesture {
    pub(crate) state: State,
    active_button: Option<Button>,
    group_click: Option<(String, [f64; 2])>,
    /// Outermost group whose frame/empty area received the previous completed click.
    group_frame_click: Option<(String, [f64; 2])>,
    /// Frame under a press on its empty interior: a click selects it, a drag marquee-selects.
    frame_click: Option<String>,
    /// Item or group a double-click press will focus on release, unless the press drags instead.
    pending_focus: Option<PendingFocus>,
    /// A press on a selected text body opens the editor only if the move remains a click.
    pending_text_edit: Option<String>,
    /// Locked group entered by a double-click (#38, #86): presses and marquees then pick its direct
    /// children until an outside click or `leave_group` (Escape).
    pub(crate) entered_group: Option<String>,
    /// Settings the gesture reads (`sync_settings`).
    pub(crate) opts: GestureOpts,
    /// A plain press on a grouped item inside a larger selection: a release without a drag narrows to it.
    narrow_to: Option<String>,
    ink_serial: u64,
}

impl Gesture {
    /// Start a gesture or emit an immediate click outcome on pointer press.
    pub fn down(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        let mut outcomes = match &self.state {
            State::Marquee { mode, .. } => vec![clear_marquee(*mode)],
            State::CropRegion { .. } => vec![Outcome::CropOutline(None)],
            State::Create { ink: Some(_), .. } => vec![Outcome::LiveInk],
            State::Erase { .. } => vec![Outcome::Preview(Vec::new())],
            _ => Vec::new(),
        };
        outcomes.extend(self.down_inner(p, ctx));
        self.active_button = self.active().then_some(p.button);
        outcomes
    }

    fn down_inner(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        let last_group_click = self.group_click.take().filter(|_| self.active_button.is_none());
        let last_group_frame_click = self.group_frame_click.take().filter(|_| self.active_button.is_none());
        self.frame_click = None;
        self.pending_focus = None;
        self.pending_text_edit = None;
        self.narrow_to = None;
        self.state = State::Idle;
        self.active_button = None;
        // Left-button bindings (PureRef Alt+drag pan) and held letters only apply to the Select tool outside
        // crop mode and text editing, so other tools keep their own Alt/Shift gestures.
        let plain_left = p.button == Button::Left && ctx.tool == Tool::Select && !ctx.crop_mode && !ctx.editing_text;
        let primary = p.cmd || p.ctrl;
        let held_mods = crate::nav::mods(p.shift, p.alt, p.ctrl, p.cmd);
        // A held letter tool (`S`, `D`, `V`, …) owns a plain left press over any re-bound mouse action.
        let bindable = (p.button != Button::Left || (plain_left && p.held.is_none())) && !ctx.read_only;
        // Mouse controls the user re-bound (`mouseBindings`); un-bound actions keep their built-in gestures.
        let bound = if bindable { ctx.mouse.override_action(p.button, held_mods, ctx.platform) } else { None };
        let canvas_select = ctx.tool == Tool::Select && !ctx.crop_mode && !ctx.editing_text;
        if canvas_select && let Some(action @ (MouseAction::ContinuousSelect | MouseAction::ContinuousDeselect)) = bound {
            let add = action == MouseAction::ContinuousSelect;
            self.state = State::ContinuousSelect { add };
            return continuous_select_at(ctx, ctx.camera.to_world(p.at), add).into_iter().collect();
        }
        if canvas_select && p.button != Button::Left && bound == Some(MouseAction::Rotate)
            && let Some(outcomes) = self.start_body_rotate(p, ctx, None)
        {
            return outcomes;
        }
        // Built-in chords: ⌥⌘ scale unless Scale was re-bound; ⌥⇧ flip / ⌥⇧⌘ opacity unless the press is
        // re-bound to another action.
        let scale_chord = if ctx.mouse.is_overridden(MouseAction::Scale) {
            bound == Some(MouseAction::Scale)
        } else {
            bound.is_none() && plain_left && p.alt && primary && !p.shift
        };
        let fixed_chord = bound.is_none() && plain_left && p.alt && p.shift;
        // Selection modifier drags (⌥⇧ flip, ⌥⇧⌘ opacity, ⌥⌘ scale) take precedence over nav-preset
        // Alt-pan. Like PureRef they act on the current selection wherever the press lands (empty canvas too,
        // keeping the selection); with nothing selected a press on an item selects it first, and empty canvas
        // falls through to today's preset behaviour.
        if canvas_select && !ctx.read_only && (scale_chord || fixed_chord) {
            let world = ctx.camera.to_world(p.at);
            // A selection that holds only locked items / bound connectors keeps the selection and does nothing:
            // no re-selection, no marquee, no pan.
            if !ctx.selection.is_empty() && unlocked_originals(ctx.selection, ctx, self.entered_group.as_deref()).is_empty() {
                return Vec::new();
            }
            let selected = unlocked_originals(ctx.selection, ctx, self.entered_group.as_deref());
            // With nothing selected, resolve the press like ⌘ rotate: an unlocked item (same hit as held `V`: a
            // locked item on top never hides the unlocked one below), else a group's exposed fill or empty interior.
            let (hit, fill_ids) = if selected.is_empty() {
                let top = select::hit_at(ctx.items, world, ctx.camera.zoom).map(|idx| ctx.items[idx]);
                match fill_press_target(ctx, world, top) {
                    Some(ids) => (None, Some(ids)),
                    None => match top {
                        Some(item) => (Some(item), None),
                        None => {
                            let slop = if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX };
                            (None, group_frame_hit(ctx, world, None, p.at, slop).map(|(_, ids, _)| ids))
                        }
                    },
                }
            } else {
                (None, None)
            };
            if !selected.is_empty() || hit.is_some() || fill_ids.is_some() {
                let (originals, outcomes) = match (hit, fill_ids) {
                    (Some(item), _) => {
                        let (next_selection, outcomes) = select_for_press(item, false, ctx, self.entered_group.as_deref());
                        (unlocked_originals(&next_selection, ctx, self.entered_group.as_deref()), outcomes)
                    }
                    (None, Some(ids)) => (unlocked_originals(&ids, ctx, self.entered_group.as_deref()), vec![Outcome::Select(ids)]),
                    (None, None) => (selected, Vec::new()),
                };
                if originals.is_empty() || in_locked_group(&originals, ctx, self.entered_group.as_deref()) {
                    return outcomes;
                }
                let kind = match (scale_chord, primary) {
                    (true, _) => ModDragKind::Scale,
                    (false, true) => ModDragKind::Opacity,
                    (false, false) => ModDragKind::Flip,
                };
                let frame = matches!(kind, ModDragKind::Scale | ModDragKind::Flip)
                    .then(|| transform::group_frame(originals.iter()));
                // The opacity readout appears once the drag passes the slop, like the preview.
                self.state = State::ModDrag {
                    kind,
                    originals,
                    frame,
                    start_screen: p.at,
                    pointer: p.at,
                    opacity_pct: None,
                    had_preview: false,
                };
                return outcomes;
            }
            if select::hit_any_at(ctx.items, world, ctx.camera.zoom).is_some() {
                // Only locked items here: no modifier drag, and no preset Alt-pan either.
                return Vec::new();
            }
        }
        let held = if plain_left && !ctx.read_only { p.held } else { None };
        // A re-bound camera drag, else the preset's — unless the press is re-bound to another action (or a
        // held letter owns a plain left press).
        let act = if bound.is_some() {
            bound.and_then(MouseAction::act)
        } else if p.button != Button::Left || (plain_left && held.is_none()) {
            ctx.nav.preset.act(p.button, held_mods)
        } else {
            None
        };
        // Bypass space-pan when Shift+Space presses on an unlocked item in Select mode so ⇧+Space starts
        // a 2D neighbour-snapping move under presets that use Space for panning (miref/blender/maya/photoshop).
        let space_pan = p.space
            && ctx.nav.preset.space_pan
            && !(plain_left
                && !ctx.read_only
                && p.shift
                && select::hit_at(ctx.items, ctx.camera.to_world(p.at), ctx.camera.zoom).is_some());
        let act = if p.button == Button::Left && (ctx.tool == Tool::Hand || space_pan) {
            Some(Act::Pan)
        } else if held == Some('z') {
            Some(Act::Zoom)
        } else {
            act
        };
        if ctx.read_only && act.is_none() && p.button == Button::Left {
            // Locks guard edits, so a viewer opens locked media too: the topmost content item under the pointer.
            let world = ctx.camera.to_world(p.at);
            let top = ctx.items.iter().copied()
                .filter(|i| !i.hidden && !matches!(i.kind, Kind::Page | Kind::Frame) && select::point_in_item(i, world))
                .max_by(|a, b| a.z.total_cmp(&b.z));
            if p.clicks >= 2 && let Some(item) = top {
                match item.kind {
                    Kind::Image => return vec![Outcome::OpenImage(item.id.clone())],
                    Kind::Gif | Kind::Video | Kind::Embed => return vec![Outcome::OpenPlayer(item.id.clone())],
                    _ => {}
                }
            }
            if ctx.drag_copy
                && !ctx.coarse
                && ctx.tool == Tool::Select
                && let Some(idx) = select::hit_any_at(ctx.items, world, ctx.camera.zoom)
            {
                let item = ctx.items[idx];
                let (next_selection, outcomes) = select_for_press(item, p.shift, ctx, self.entered_group.as_deref());
                if !next_selection.is_empty() {
                    self.state = State::DragCopyOnly {
                        start_screen: p.at,
                        dragged: false,
                    };
                }
                return outcomes;
            }
            if !ctx.canvas_locked {
                self.state = State::Pan { start: p.at, camera: ctx.camera, coarse_tap: None, dragged: true };
            }
            return Vec::new();
        }
        if act.is_some() || p.button != Button::Left {
            if !ctx.canvas_locked {
                self.state = match act {
                    Some(Act::Pan) => State::Pan { start: p.at, camera: ctx.camera, coarse_tap: None, dragged: true },
                    Some(Act::Zoom) => State::Zoom { start: p.at, camera: ctx.camera },
                    // The shell moves the window; a click without travel still opens the context menu.
                    Some(Act::MoveWindow) | None => State::Idle,
                };
            }
            return Vec::new();
        }
        let world = ctx.camera.to_world(p.at);
        if ctx.tool == Tool::Eyedropper {
            return vec![Outcome::PickPixel(p.at, if p.shift { 1 } else if p.alt { 2 } else { 0 })];
        }
        if ctx.tool == Tool::Connector {
            return if let Some(idx) = select::connector_target_at(ctx.items, world, ctx.camera.zoom) {
                self.state = State::Connect {
                    start_id: ctx.items[idx].id.clone(),
                    current: world,
                    hover_id: None,
                    had_preview: false,
                };
                Vec::new()
            } else {
                vec![Outcome::ConnectorHint]
            };
        }
        if ctx.tool == Tool::Draw && ctx.draw_mode == DrawMode::Eraser {
            if !is_finite_point(world) {
                return Vec::new();
            }
            let mut hit = Vec::new();
            let mut cache = select::EraseCache::default();
            let marked = erase_mark(ctx, world, world, &mut hit, &mut cache);
            let out = if marked { vec![Outcome::Preview(faded(&hit))] } else { Vec::new() };
            self.state = State::Erase { last: world, hit, cache };
            return out;
        }
        let is_draw_shape = ctx.draw_session
            && matches!(ctx.tool, Tool::Rectangle | Tool::Ellipse)
            && !ctx.shape_tool.is_line();
        if ctx.tool == Tool::Draw || (ctx.tool == Tool::Rectangle && ctx.shape_tool.is_line()) || is_draw_shape {
            if !is_finite_point(world) {
                return Vec::new();
            }
            let line = p.shift || (ctx.tool == Tool::Rectangle && ctx.shape_tool.is_line()) || is_draw_shape;
            let pressure = p.pressure();
            let zoom = ctx.camera.zoom;
            let ink = if ctx.tool == Tool::Draw && !line && ctx.draw_mode == DrawMode::Pen {
                self.ink_serial = self.ink_serial.wrapping_add(1);
                start_ink(world, p, ctx, self.ink_serial).map(Box::new)
            } else {
                None
            };
            let smoother = (ctx.tool == Tool::Draw && !line && ink.is_none()).then(|| {
                let mut smoother =
                    crate::sketch::IncrementalSmoother::new(zoom, ctx.draw_mode == DrawMode::Pen);
                smoother.push(world, pressure);
                smoother
            });
            let sketch_points = if ctx.tool == Tool::Draw && !line && ctx.draw_mode == DrawMode::Sketch {
                vec![world]
            } else {
                Vec::new()
            };
            // A freehand stroke shows its dot right away, so a tap commits what was on screen.
            let mut preview = None;
            let out = match &smoother {
                Some(smoother) => {
                    vec![Outcome::Preview(vec![refresh_freehand_preview(&mut preview, smoother, ctx, zoom)])]
                }
                None if ink.is_some() => vec![Outcome::LiveInk],
                None => Vec::new(),
            };
            self.state = State::Create {
                tool: ctx.tool,
                start: world,
                end: world,
                sketch_points,
                smoother,
                ink,
                preview,
                last_pressure: pressure,
                line,
                zoom,
            };
            return out;
        }
        if ctx.tool != Tool::Select {
            return vec![Outcome::Place(world)];
        }
        if held == Some('s') {
            self.state = State::ColorProbe { at: p.at };
            return vec![Outcome::PickPixel(p.at, 3)];
        }
        if held == Some('c') {
            if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
                let item = ctx.items[idx];
                if !item.locked && transform::crop_capable(item) {
                    let mut outcomes = Vec::new();
                    if ctx.selection != [item.id.as_str()] {
                        outcomes.push(Outcome::Select(vec![item.id.clone()]));
                    }
                    let uv = crop_uv_clamped(item, world, true);
                    self.state = State::CropRegion {
                        original: item.clone(),
                        shape: CropShape::Rect,
                        start_screen: p.at,
                        points: vec![uv],
                        from_held: true,
                    };
                    return outcomes;
                }
            }
            return Vec::new();
        }
        if held == Some('d') {
            if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
                let item = ctx.items[idx];
                if !item.locked && transform::crop_capable(item) {
                    self.state = State::CoordProbe { item_id: item.id.clone(), at: p.at, world };
                }
            }
            return Vec::new();
        }
        if held == Some('v') && p.shift {
            if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
                let item = ctx.items[idx];
                if !item.locked && transform::crop_capable(item) && item.crop.is_some() {
                    let mut outcomes = Vec::new();
                    if ctx.selection != [item.id.as_str()] {
                        outcomes.push(Outcome::Select(vec![item.id.clone()]));
                    }
                    self.state = State::CropZoom {
                        original: item.clone(),
                        start_screen: p.at,
                        anchor_world: world,
                        last_screen: p.at,
                        had_preview: false,
                    };
                    return outcomes;
                }
            }
            return Vec::new();
        }
        // Held V pans the crop (Option/Alt + drag pans the camera in every preset).
        if held == Some('v') && !p.shift {
            if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
                let item = ctx.items[idx];
                if !item.locked && transform::crop_capable(item) && item.crop.is_some() {
                    let mut outcomes = Vec::new();
                    if ctx.selection != [item.id.as_str()] {
                        outcomes.push(Outcome::Select(vec![item.id.clone()]));
                    }
                    self.state = State::CropPan {
                        original: item.clone(),
                        start: world,
                        last_world: world,
                        had_preview: false,
                    };
                    return outcomes;
                }
            }
        }
        // Cross-board copy can hit a locked item above an unlocked one on fine pointers.
        let hit = if ctx.drag_copy && !ctx.coarse {
            select::hit_any_at(ctx.items, world, ctx.camera.zoom)
        } else {
            select::hit_at(ctx.items, world, ctx.camera.zoom)
        }
        .map(|idx| ctx.items[idx]);
        // An exposed group fill selects and moves its whole group; it is never an item hit. A group
        // frame takes the press when its own members sit above that fill, so a press inside a child
        // group's frame (fill drawn or not) drills one level deeper; a fill drawn above an unrelated
        // group's frame wins instead, so an overlapping opaque group selects what the user sees.
        let frame_pick = frame_press_target(ctx, world, hit);
        let fill_pick = fill_press_target(ctx, world, hit);
        let fill = match (frame_pick, fill_pick) {
            // One rule for every press kind (`group_fill::frame_outranks_fill`): the frame wins a
            // press over an exposed fill only when it drills into that fill's own group or when its
            // lowest member is painted above the fill.
            (Some((group, ids)), Some(fill_ids)) => {
                let frame_wins = crate::group_fill::exposed_fill_at(ctx.group_fills, world, hit.map(|item| item.z))
                    .is_none_or(|f| crate::group_fill::frame_outranks_fill(ctx.groups, &group, ids_min_z(&ids, ctx), f));
                Some(if frame_wins { ids } else { fill_ids })
            }
            (Some((_, ids)), None) => Some(ids),
            (None, fill) => fill,
        };
        let hit = if fill.is_some() { None } else { hit };
        // Entered group (#38, #86): a click outside it leaves; a double-click on a locked group enters it.
        if p.button == Button::Left && !p.shift
            && let Some(entered) = self.entered_group.clone()
            && !hit.is_some_and(|item| inside_group(item, ctx, &entered))
        {
            self.entered_group = None;
        }
        let edit_click = plain_left && !ctx.read_only && bound.is_none()
            && p.held.is_none() && !p.shift && !p.alt && !p.cmd && !p.ctrl && !p.space;
        // Double-clicking an unlocked item with text (text, note, shape label, chip, swatch, table, frame title) inside an unlocked group opens its editor directly
        // instead of stepping through group drill-in (locked groups still guard edits).
        let direct_text_edit = edit_click
            && hit.is_some_and(|item| {
                !item.locked
                    && (matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse
                        | Kind::Chip | Kind::Swatch | Kind::Table)
                        || (item.kind == Kind::Frame && ctx.tool == Tool::Select
                            && select::to_local(item, world)[1] < 0.))
                    && locked_scope_group(item, ctx, self.entered_group.as_deref()).is_none()
            });
        // A double-click enters the locked group that guards the item, a nested child group included:
        // its members then drill and move individually until the user clicks outside it.
        if plain_left && p.clicks >= 2 && !p.shift
            && let Some(item) = hit
            && let Some(group) = locked_scope_group(item, ctx, self.entered_group.as_deref()).or_else(|| {
                (group_first(ctx) && !item.locked && !direct_text_edit)
                    .then(|| scoped_group(item, ctx, self.entered_group.as_deref()))
                    .flatten()
                    .filter(|g| !g.starts_with(crate::attach::PREFIX))
            })
        {
            self.entered_group = Some(group.to_owned());
            let ids = entered_ids(item, ctx, group);
            return if ids.as_slice() == ctx.selection { Vec::new() } else { vec![Outcome::Select(ids)] };
        }
        let slop = if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX };
        let double_click = |item: &Node| {
            // The platform counts nearby presses, including presses on other canvas targets.
            // Enter a grouped item only after a completed click on that same item near the same point,
            // except unlocked text/note items which always open directly on double-click.
            let same_group_member = last_group_click
                .as_ref()
                .is_some_and(|(id, start)| id == &item.id && screen_dist(p.at, *start) <= slop)
                && ctx.selection.contains(&item.id);
            if p.clicks >= 2 && !p.shift && !item.locked && item.kind == Kind::Frame && ctx.tool == Tool::Select
                && select::to_local(item, world)[1] < 0.
            {
                // The title sits above the frame: a double-click renames it (the border still zooms).
                Some(Outcome::BeginEdit(item.id.clone()))
            } else if p.clicks >= 2 && !p.shift && !item.locked
                && (item.group.is_none() || same_group_member || direct_text_edit)
            {
                // A grouped stroke has no double-click action: it drills in, so it can be detached.
                let drilled_in = ctx.selection == [item.id.as_str()];
                double_click_outcome(item, drilled_in).or_else(|| {
                    (item.group.is_some() && item.kind == Kind::Path)
                        .then(|| Outcome::Select(vec![item.id.clone()]))
                })
            } else {
                None
            }
        };
        // Over a text body, a double-click opens the editor even where a resize handle overlaps it.
        // The handles still get first refusal for single presses, including drag-to-resize.
        if edit_click && p.clicks >= 2
            && let Some(item) = hit.filter(|item| matches!(item.kind, Kind::Text | Kind::Note))
            && let Some(outcome) = double_click(item)
        {
            return vec![outcome];
        }
        // Focus is view-only, so a double-click on a locked image, GIF, video or frame on top still zooms to it
        // (locks guard edits; a locked member cannot be drilled into, so it focuses at once).
        if !ctx.crop_mode && !ctx.editing_text && p.clicks >= 2 && !p.shift && p.button == Button::Left
            && let Some(item) = select::hit_any_at(ctx.items, world, ctx.camera.zoom).map(|idx| ctx.items[idx])
            && item.locked
            && matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Frame)
        {
            return vec![Outcome::FocusToggle(item.id.clone())];
        }
        if !ctx.crop_mode && !ctx.editing_text
            && let Some(item) = hit
            && ctx.coarse
            && let Some(outcome) = double_click(item)
        {
            return vec![outcome];
        }
        if ctx.selection.len() == 1 {
            if let Some(item) = ctx.items.iter().copied().find(|i| {
                i.id == ctx.selection[0]
                    && !i.locked
                    && locked_scope_group(i, ctx, self.entered_group.as_deref()).is_none()
            }) {
                if ctx.crop_mode {
                    if transform::crop_capable(item) {
                        if ctx.crop_shape != CropShape::Rect || item.crop_shape != CropShape::Rect {
                            if let Some(uv) = transform::crop_start_uv(item, world, ctx.camera.zoom) {
                                self.state = if p.alt && item.crop.is_some() {
                                    State::CropPan { original: item.clone(), start: world, last_world: world, had_preview: false }
                                } else {
                                    State::CropRegion {
                                        original: item.clone(),
                                        shape: ctx.crop_shape,
                                        start_screen: p.at,
                                        points: vec![uv],
                                        from_held: false,
                                    }
                                };
                                return Vec::new();
                            }
                        } else if let Some(edge) = transform::crop_handle_at(item, world, ctx.camera.zoom) {
                            self.state = State::Crop { original: item.clone(), edge, start: world, had_preview: false };
                            return Vec::new();
                        } else if transform::point_in_crop_frame(item, world)
                            || (p.alt && transform::crop_start_uv(item, world, ctx.camera.zoom).is_some())
                        {
                            self.state = State::CropPan { original: item.clone(), start: world, last_world: world, had_preview: false };
                            return Vec::new();
                        }
                    }
                } else if ctx.editing_text {
                    if matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse) {
                        let metrics = select::handle_metrics(ctx.coarse).with_hit_scale(ctx.handle_scale);
                        if let Some(handle) = select::handle_at_with_band(item, &ctx.camera, p.at, metrics, p.clicks < 2) {
                            self.state = State::Resize {
                                target: TransformTarget::Item(item.clone()),
                                handle,
                                start: world,
                                had_preview: false,
                            };
                            return Vec::new();
                        }
                    }
                } else {
                    let metrics = select::handle_metrics(ctx.coarse).with_hit_scale(ctx.handle_scale);
                    if let Some(end) = select::connector_end_at(item, &ctx.camera, p.at, metrics) {
                        let fixed_id = match end {
                            select::ConnectorEnd::Start => item.end_binding.clone(),
                            select::ConnectorEnd::End => item.start_binding.clone(),
                        };
                        self.state = State::Reconnect {
                            original: item.clone(),
                            end,
                            fixed_id,
                            current: world,
                            hover_id: None,
                            had_preview: false,
                        };
                        return Vec::new();
                    }
                    match handle_hit_at(item, &ctx.camera, p.at, metrics, p.clicks < 2) {
                        Some(HandleHit::Param(kind)) => {
                            self.state = State::ParamHandle {
                                original: item.clone(),
                                kind,
                                start: world,
                                had_preview: false,
                            };
                            return Vec::new();
                        }
                        Some(HandleHit::Resize(handle)) => {
                            self.state = State::Resize {
                                target: TransformTarget::Item(item.clone()),
                                handle,
                                start: world,
                                had_preview: false,
                            };
                            return Vec::new();
                        }
                        None => {}
                    }
                    if let Some(edge) = select::rotate_zone_at_with(item, &ctx.camera, p.at, metrics) {
                        self.state = rotate_state(TransformTarget::Item(item.clone()), edge, world, p.at);
                        return Vec::new();
                    }
                }
            }
        }
        if !ctx.crop_mode && !ctx.editing_text
            && let Some((group, members)) = crate::doc::selected_group(
                ctx.groups, ctx.items, ctx.unshown_group_members, ctx.selection,
            )
        {
            let padded = ctx.group_fills.iter().any(|f| f.group == group);
            let mut frame = group_frame_in(ctx, group, &members);
            frame.locked |= ctx.unshown_group_members.iter().any(|item| item.locked);
            // A locked Group record locks the whole group like the core's frame, at any depth: every
            // member (and hidden member) is checked, so a locked child group inside the selection
            // never gets live handles and a selected child of a locked parent never hides them.
            frame.locked |= members.iter().copied().chain(ctx.unshown_group_members.iter().copied())
                .any(|node| locked_scope_group(node, ctx, self.entered_group.as_deref()).is_some());
            let metrics = select::handle_metrics(ctx.coarse).with_hit_scale(ctx.handle_scale);
            let handle = (!frame.locked)
                .then(|| select::handle_at_with_band(&frame, &ctx.camera, p.at, metrics, p.clicks < 2))
                .flatten();
            let edge = (!frame.locked).then(|| select::rotate_zone_at_with(&frame, &ctx.camera, p.at, metrics)).flatten();
            if handle.is_some() || edge.is_some() {
                // `frame` carries the background rect; this is the members' bounds inside it, and
                // `extents` the drawn bounds plus one PAD per nesting level below this group.
                let member_frame = padded.then(|| transform::group_frame(members.iter().copied()));
                let extents = padded
                    .then(|| resize::group_extents(ctx.groups, group, members.iter().copied()))
                    .unwrap_or_default();
                let members = members.into_iter()
                    .chain(ctx.unshown_group_members.iter().copied())
                    .cloned()
                    .collect();
                let target = TransformTarget::Group { frame, members, member_frame, extents };
                self.state = match (handle, edge) {
                    (Some(handle), _) => State::Resize { target, handle, start: world, had_preview: false },
                    (None, Some(edge)) => rotate_state(target, edge, world, p.at),
                    _ => unreachable!(),
                };
                return Vec::new();
            }
        }
        // Ungrouped multi-selection: one box, any handle scales every item uniformly (PureRef).
        if !ctx.crop_mode && !ctx.editing_text && ctx.selection.len() >= 2
            && crate::doc::selected_group(ctx.groups, ctx.items, ctx.unshown_group_members, ctx.selection).is_none()
        {
            let sel_ids: std::collections::HashSet<&str> = ctx.selection.iter().map(String::as_str).collect();
            let selected: Vec<&Node> = ctx.items.iter().copied().filter(|item| sel_ids.contains(item.id.as_str())).collect();
            if let Some((frame, members)) = multi_scale(&selected, ctx.unshown_group_members, ctx.groups, self.entered_group.as_deref()) {
                let metrics = select::handle_metrics(ctx.coarse).with_hit_scale(ctx.handle_scale);
                let handle = select::handle_at_with_band(&frame, &ctx.camera, p.at, metrics, p.clicks < 2);
                let edge = select::rotate_zone_at_with(&frame, &ctx.camera, p.at, metrics);
                if handle.is_some() || edge.is_some() {
                    let members = members.into_iter().cloned().collect();
                    let target = TransformTarget::Group { frame, members, member_frame: None, extents: Vec::new() };
                    self.state = match (handle, edge) {
                        (Some(handle), _) => State::Resize { target, handle, start: world, had_preview: false },
                        (None, Some(edge)) => rotate_state(target, edge, world, p.at),
                        _ => unreachable!(),
                    };
                    return Vec::new();
                }
            }
        }
        // PureRef "Left MB + ⌘/Ctrl" rotates the item under the pointer (free); with Shift it snaps to 15°.
        // After every handle check, so ⌘-drag on a handle keeps its snap-disabled resize / param / connector end.
        // macOS Ctrl+click is a right-click, so only ⌘ counts there.
        // A re-bound Rotate follows its binding; otherwise the built-in chord (macOS Ctrl+click is a
        // right-click, so only ⌘ counts there).
        let rotate_chord = if ctx.mouse.is_overridden(MouseAction::Rotate) {
            bound == Some(MouseAction::Rotate)
        } else {
            bound.is_none() && !p.alt && (p.cmd || (p.ctrl && ctx.platform != crate::Platform::Mac))
        };
        if plain_left && !ctx.read_only && p.held.is_none() && rotate_chord
            && let Some(outcomes) = self.start_body_rotate(p, ctx, fill.as_deref())
        {
            return outcomes;
        }
        if let Some(ids) = fill {
            let same = same_set(ctx.selection, &ids);
            // Double-click on an exposed fill zooms to the group on release (a drag moves it instead).
            if p.clicks >= 2 && !p.shift && p.button == Button::Left
                && let Some(group) = crate::doc::selected_group(
                    ctx.groups, ctx.items, ctx.unshown_group_members, &ids,
                ).map(|(group, _)| group.to_owned())
            {
                let any_unlocked = ctx.items.iter().any(|i| !i.locked && ids.contains(&i.id));
                self.pending_focus = Some(PendingFocus::Group { root: group, members: any_unlocked.then(|| ids.clone()) });
            }
            if ctx.coarse {
                if same {
                    let originals = unlocked_originals(&ids, ctx, self.entered_group.as_deref());
                    if !originals.is_empty() {
                        self.state = State::Move {
                            start: world,
                            start_screen: p.at,
                            originals,
                            had_preview: false,
                            coarse: true,
                            held_at: None,
                        };
                    }
                } else {
                    self.state = State::Pan {
                        start: p.at,
                        camera: ctx.camera,
                        coarse_tap: Some(TapTarget::Item { id: ids[0].clone(), group_ids: ids }),
                        dragged: false,
                    };
                }
                return Vec::new();
            }
            let mut outcomes = Vec::new();
            let next = if p.shift && !p.space {
                let mut next = ctx.selection.to_vec();
                if ids.iter().all(|id| next.contains(id)) {
                    next.retain(|id| !ids.contains(id));
                } else {
                    for id in &ids {
                        if !next.contains(id) {
                            next.push(id.clone());
                        }
                    }
                }
                outcomes.push(Outcome::Select(next.clone()));
                next
            } else if same {
                ctx.selection.to_vec()
            } else {
                outcomes.push(Outcome::Select(ids.clone()));
                ids
            };
            let originals = unlocked_originals(&next, ctx, self.entered_group.as_deref());
            if !originals.is_empty() {
                self.state = State::Move {
                    start: world,
                    start_screen: p.at,
                    originals,
                    had_preview: false,
                    coarse: false,
                    held_at: None,
                };
            } else if let Some(PendingFocus::Group { root, members }) = self.pending_focus.take() {
                // Nothing can move (fully locked group): the double-click focuses at once.
                outcomes.extend(group_focus_outcomes(ctx, root, members));
            }
            return outcomes;
        }
        if ctx.coarse {
            if let Some(item) = hit {
                if let Some(outcome) = double_click(item) {
                    return vec![outcome];
                }
                if !p.shift && item.group.is_some() {
                    self.group_click = Some((item.id.clone(), p.at));
                }
                if !p.shift && ctx.selection.iter().any(|id| id == &item.id) {
                    let originals = unlocked_originals(ctx.selection, ctx, self.entered_group.as_deref());
                    if !originals.is_empty() {
                        self.state = State::Move {
                            start: world,
                            start_screen: p.at,
                            originals,
                            had_preview: false,
                            coarse: true,
                            held_at: None,
                        };
                    }
                    return Vec::new();
                }
                let group_ids = group_ids_for(item, ctx, self.entered_group.as_deref());
                self.state = State::Pan {
                    start: p.at,
                    camera: ctx.camera,
                    coarse_tap: Some(TapTarget::Item { id: item.id.clone(), group_ids }),
                    dragged: false,
                };
                return Vec::new();
            }
            if !ctx.crop_mode && !ctx.editing_text && !p.shift {
                if p.clicks >= 2
                    && let Some((root, members, any_unlocked)) =
                        group_frame_hit(ctx, world, last_group_frame_click.as_ref(), p.at, slop)
                {
                    // Focus waits for the release: a double-tap press that drags pans instead.
                    self.pending_focus = Some(PendingFocus::Group {
                        root,
                        members: any_unlocked.then_some(members),
                    });
                    self.state = State::Pan {
                        start: p.at,
                        camera: ctx.camera,
                        coarse_tap: Some(TapTarget::Empty),
                        dragged: false,
                    };
                    return Vec::new();
                }
                if p.clicks == 1
                    && let Some((root, _, _)) = group_frame_hit(ctx, world, None, p.at, slop)
                {
                    self.group_frame_click = Some((root, p.at));
                }
            }
            self.state = State::Pan {
                start: p.at,
                camera: ctx.camera,
                coarse_tap: Some(TapTarget::Empty),
                dragged: false,
            };
            return Vec::new();
        }
        if let Some(item) = hit {
            if item.locked {
                let (next_selection, outcomes) = select_for_press(item, p.shift, ctx, self.entered_group.as_deref());
                if !next_selection.is_empty() {
                    self.state = State::DragCopyOnly {
                        start_screen: p.at,
                        dragged: false,
                    };
                }
                return outcomes;
            }
            // Focus waits for the release: a double-click press that drags moves the item instead.
            let focus = match double_click(item) {
                Some(Outcome::FocusToggle(id)) => Some(id),
                Some(outcome) => return vec![outcome],
                None => None,
            };
            if !p.shift && item.group.is_some() {
                self.group_click = Some((item.id.clone(), p.at));
                if ctx.canvas_first && !group_first(ctx) && ctx.selection.len() > 1 && ctx.selection.contains(&item.id) {
                    self.narrow_to = Some(item.id.clone());
                }
            }
            let (next_selection, mut outcomes) = select_for_press(item, p.shift && !p.space, ctx, self.entered_group.as_deref());
            let originals = unlocked_originals(&next_selection, ctx, self.entered_group.as_deref());
            if let Some(id) = focus {
                if originals.is_empty() {
                    outcomes.push(Outcome::FocusToggle(id));
                    return outcomes;
                }
                self.pending_focus = Some(PendingFocus::Item(id));
            }
            if !originals.is_empty() {
                if edit_click && p.clicks == 1
                    && matches!(item.kind, Kind::Text | Kind::Note)
                    && ctx.selection == [item.id.as_str()]
                {
                    self.pending_text_edit = Some(item.id.clone());
                }
                self.state = State::Move {
                    start: world,
                    start_screen: p.at,
                    originals,
                    had_preview: false,
                    coarse: false,
                    held_at: None,
                };
            } else if ctx.drag_copy && !next_selection.is_empty() {
                self.state = State::DragCopyOnly {
                    start_screen: p.at,
                    dragged: false,
                };
            }
            return outcomes;
        }
        if !ctx.crop_mode && !ctx.editing_text && !p.shift {
            if p.clicks >= 2
                && let Some((root, members, any_unlocked)) =
                    group_frame_hit(ctx, world, last_group_frame_click.as_ref(), p.at, slop)
            {
                self.pending_focus = Some(PendingFocus::Group {
                    root,
                    members: any_unlocked.then_some(members),
                });
                self.state = State::Marquee {
                    start_screen: p.at,
                    held_at: None,
                    dragged: false,
                    mode: ctx.select_mode,
                    points: vec![world],
                    base: ctx.selection.to_vec(),
                };
                return Vec::new();
            }
            if p.clicks == 1
                && let Some((root, _, _)) = group_frame_hit(ctx, world, None, p.at, slop)
            {
                self.group_frame_click = Some((root, p.at));
            }
        }
        // A press on empty space inside a multi-selection's box drags the whole selection (PureRef).
        if !p.shift && !ctx.crop_mode && !ctx.editing_text && ctx.selection.len() > 1 {
            let originals = unlocked_originals(ctx.selection, ctx, self.entered_group.as_deref());
            if !originals.is_empty() && inside_selection_box(ctx, world) {
                self.state = State::Move {
                    start: world,
                    start_screen: p.at,
                    originals,
                    had_preview: false,
                    coarse: false,
                    held_at: None,
                };
                return Vec::new();
            }
        }
        let mut outcomes = Vec::new();
        self.frame_click = (!p.shift && !ctx.crop_mode && !ctx.editing_text && !ctx.read_only && p.button == Button::Left)
            .then(|| frame_interior_at(ctx.items, world))
            .flatten();
        if !p.shift && !ctx.selection.is_empty() {
            outcomes.push(Outcome::Select(Vec::new()));
        }
        self.state = State::Marquee {
            start_screen: p.at,
            held_at: None,
            dragged: true,
            mode: ctx.select_mode,
            points: vec![world],
            base: ctx.selection.to_vec(),
        };
        outcomes
    }

    /// Update an active gesture as the pointer moves.
    /// Body rotate (⌘-drag, or a re-bound Rotate button): like PureRef, turns the current selection around
    /// its centre wherever the press lands (empty canvas too, keeping the selection). With nothing selected:
    /// the item under the pointer, else a group's exposed fill or empty interior/padding.
    fn start_body_rotate(&mut self, p: &Pointer, ctx: &Ctx, fill: Option<&[String]>) -> Option<Vec<Outcome>> {
        let world = ctx.camera.to_world(p.at);
        let slop = if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX };
        let has_selection = !ctx.selection.is_empty();
        let item = select::hit_at(ctx.items, world, ctx.camera.zoom).map(|idx| ctx.items[idx]);
        let fill_owned;
        let fill = match fill {
            Some(ids) => Some(ids),
            None => {
                fill_owned = fill_press_target(ctx, world, item);
                fill_owned.as_deref()
            }
        };
        let (ids, item) = match (item, fill) {
            _ if has_selection => (ctx.selection.to_vec(), None),
            (_, Some(ids)) => (ids.to_vec(), None),
            (Some(item), None) if item.kind != Kind::Connector => (Vec::new(), Some(item)),
            (Some(_), None) => return None,
            (None, None) => (group_frame_hit(ctx, world, None, p.at, slop)?.1, None),
        };
        let (next_selection, outcomes) = match item {
            Some(item) => select_for_press(item, false, ctx, self.entered_group.as_deref()),
            None if same_set(ctx.selection, &ids) => (ids, Vec::new()),
            None => (ids.clone(), vec![Outcome::Select(ids)]),
        };
        let originals: Vec<Node> = unlocked_originals(&next_selection, ctx, self.entered_group.as_deref())
            .into_iter()
            .filter(|n| n.kind != Kind::Connector)
            .collect();
        if originals.is_empty() || in_locked_group(&originals, ctx, self.entered_group.as_deref()) {
            return Some(outcomes);
        }
        let target = match originals.as_slice() {
            [only] => TransformTarget::Item(only.clone()),
            _ => {
                let members: Vec<Node> = originals
                    .into_iter()
                    .chain(ctx.unshown_group_members.iter().copied().cloned())
                    .collect();
                let fill = crate::doc::selected_group(ctx.groups, ctx.items, ctx.unshown_group_members, ctx.selection)
                    .and_then(|(group, _)| ctx.group_fills.iter().find(|f| f.group == group));
                let mut frame = transform::group_frame(members.iter());
                if let Some(fill) = fill {
                    (frame.x, frame.y, frame.width, frame.height) = (fill.rect[0], fill.rect[1], fill.rect[2], fill.rect[3]);
                }
                let member_frame = fill.is_some().then(|| transform::group_frame(members.iter()));
                TransformTarget::Group { frame, members, member_frame, extents: Vec::new() }
            }
        };
        self.state = rotate_state(target, RotateEdge::Right, world, p.at);
        if let State::Rotate { start_screen, .. } = &mut self.state {
            *start_screen = Some(p.at);
        }
        Some(outcomes)
    }

    pub fn moved(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        self.clear_dragged_group_click(p, ctx);
        let world = ctx.camera.to_world(p.at);
        match &mut self.state {
            State::Idle => Vec::new(),
            State::ContinuousSelect { add } => continuous_select_at(ctx, world, *add).into_iter().collect(),
            State::Pan { start, camera, dragged, .. } => {
                if !*dragged {
                    if screen_dist(p.at, *start) <= TOUCH_DRAG_PX {
                        return Vec::new();
                    }
                    *dragged = true;
                }
                if ctx.canvas_locked { return Vec::new(); }
                let next = Camera {
                    x: camera.x + p.at[0] - start[0],
                    y: camera.y + p.at[1] - start[1],
                    zoom: camera.zoom,
                    flip_x: camera.flip_x,
                };
                vec![Outcome::Camera(next)]
            }
            State::Zoom { start, camera } => {
                if ctx.canvas_locked { return Vec::new(); }
                let f = crate::nav::drag_zoom_factor(p.at[0] - start[0], p.at[1] - start[1], &ctx.nav);
                vec![Outcome::Camera(camera.zoom_at(*start, camera.zoom * f))]
            }
            State::Move { start, start_screen, originals, had_preview, coarse, held_at } => {
                if !*had_preview && screen_dist(p.at, *start_screen) <= if *coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX } {
                    return Vec::new();
                }
                let (dx, dy) = move_delta(p, *start, *start_screen, &ctx.camera);
                if dx == 0. && dy == 0. && !*had_preview {
                    return Vec::new();
                }
                *had_preview = true;
                *held_at = None;
                vec![Outcome::Preview(shifted(originals, dx, dy))]
            }
            State::Erase { last, hit, cache } => {
                if !is_finite_point(world) {
                    return Vec::new();
                }
                let marked = erase_mark(ctx, *last, world, hit, cache);
                *last = world;
                if marked { vec![Outcome::Preview(faded(hit))] } else { Vec::new() }
            }
            State::DragCopyOnly { start_screen, dragged, .. } => {
                if !*dragged && screen_dist(p.at, *start_screen) > MOUSE_DRAG_PX {
                    *dragged = true;
                }
                Vec::new()
            }
            State::Resize { target, handle, start, had_preview } => {
                if world == *start && !*had_preview {
                    return Vec::new();
                }
                *had_preview = true;
                vec![Outcome::Preview(target.resize(*handle, *start, world, p, ctx.camera.zoom, ctx.canvas_first, ctx.editing_text))]
            }
            State::ParamHandle { original, kind, start, had_preview } => {
                if world == *start && !*had_preview {
                    return Vec::new();
                }
                *had_preview = true;
                let local = item_world_to_local(original, world);
                let mut next = original.clone();
                crate::markup::apply_param_handle_drag(&mut next, *kind, local);
                vec![Outcome::Preview(vec![next])]
            }
            State::Rotate { target, start_angle, rotation, pointer, had_preview, start_screen, .. } => {
                // A body rotate (⌘-drag) waits out the click slop; edge rotates start at once.
                if !*had_preview && start_screen.is_some_and(|s| screen_dist(p.at, s) <= drag_slop(ctx)) {
                    return Vec::new();
                }
                *rotation = drag_rotation(target.frame(), *start_angle, world, p.shift && !p.alt);
                *pointer = p.at;
                *had_preview = true;
                vec![Outcome::Preview(target.rotate(*rotation, p.shift && p.alt))]
            }
            State::Crop { original, edge, start, had_preview } => {
                *had_preview = true;
                let next = crop_drag_locked(original, *edge, [world[0]-start[0], world[1]-start[1]], p);
                vec![Outcome::Preview(vec![next])]
            }
            State::CropPan { original, start, last_world, had_preview } => {
                *last_world = world;
                if world == *start && !*had_preview {
                    return Vec::new();
                }
                *had_preview = true;
                let next = transform::crop_pan(original, [world[0] - start[0], world[1] - start[1]]);
                vec![Outcome::Preview(vec![next])]
            }
            State::CropZoom { original, start_screen, anchor_world, last_screen, had_preview } => {
                *last_screen = p.at;
                let dy = p.at[1] - start_screen[1];
                // A release tremor within the click slop never zooms the crop.
                if !*had_preview && screen_dist(p.at, *start_screen) <= drag_slop(ctx) {
                    return Vec::new();
                }
                *had_preview = true;
                let factor = crate::nav::drag_zoom_factor(0.0, dy, &ctx.nav);
                let next = transform::crop_scale(original, *anchor_world, factor, false);
                vec![Outcome::Preview(vec![next])]
            }
            State::ColorProbe { at } => {
                *at = p.at;
                vec![Outcome::PickPixel(p.at, 3)]
            }
            State::CoordProbe { item_id, at, world: probe_world } => {
                *at = p.at;
                *probe_world = world;
                if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
                    let item = ctx.items[idx];
                    if !item.locked && transform::crop_capable(item) {
                        *item_id = item.id.clone();
                    }
                }
                Vec::new()
            }
            State::ModDrag { kind, originals, frame, start_screen, pointer, opacity_pct, had_preview } => {
                *pointer = p.at;
                // A release tremor within the click slop never scales, fades or flips.
                if !*had_preview && screen_dist(p.at, *start_screen) <= drag_slop(ctx) {
                    return Vec::new();
                }
                let Some(next) = apply_mod_drag(*kind, originals, frame.as_ref(), *start_screen, p.at, ctx) else {
                    return if *had_preview {
                        vec![Outcome::Preview(originals.clone())]
                    } else {
                        Vec::new()
                    };
                };
                if *kind == ModDragKind::Opacity {
                    *opacity_pct = Some(opacity_percent(&next));
                }
                *had_preview = true;
                vec![Outcome::Preview(next)]
            }
            State::Create { tool, start, end, sketch_points, smoother, ink, preview, last_pressure, line, zoom } => {
                if !is_finite_point(world) {
                    return Vec::new();
                }
                let became_line = p.shift && !*line;
                *line |= p.shift;
                let pressure = p.pressure();
                let moved = world != *end;
                if *line || moved {
                    *last_pressure = pressure;
                }
                *end = world;
                if *line {
                    if !moved && !became_line {
                        return Vec::new();
                    }
                    let mut outcomes = Vec::new();
                    if ink.take().is_some() {
                        outcomes.push(Outcome::LiveInk);
                    }
                    *smoother = None;
                    *preview = None;
                    sketch_points.clear();
                    if !create_dragged(ctx, *start, *end) {
                        outcomes.push(Outcome::Preview(Vec::new()));
                        return outcomes;
                    }
                    let end = constrained_end(*tool, ctx, *start, *end, *tool == Tool::Draw || p.shift);
                    outcomes.push(Outcome::Preview(vec![build_create_node(*tool, &[*start, end], None, ctx, *zoom, true)]));
                    return outcomes;
                }
                if let Some(builder) = ink {
                    return if builder.push(world, p.pressure.filter(|v| v.is_finite()).map(|_| pressure)) {
                        vec![Outcome::LiveInk]
                    } else {
                        Vec::new()
                    };
                }
                if ctx.draw_mode == DrawMode::Sketch {
                    sample_contour(sketch_points, world, false);
                }
                let Some(smoother) = smoother.as_mut() else {
                    if !create_dragged(ctx, *start, *end) {
                        return vec![Outcome::Preview(Vec::new())];
                    }
                    let end = constrained_end(*tool, ctx, *start, *end, p.shift);
                    return vec![Outcome::Preview(vec![build_create_node(*tool, &[*start, end], None, ctx, *zoom, true)])];
                };
                smoother.set_zoom(ctx.camera.zoom);
                if !smoother.push(world, pressure) {
                    // Same position again: the ink on screen is already current.
                    return Vec::new();
                }
                vec![Outcome::Preview(vec![refresh_freehand_preview(preview, smoother, ctx, *zoom)])]
            }
            State::Connect { start_id, current, hover_id, had_preview } => {
                *current = world;
                *had_preview = true;
                let Some(start_item) = ctx.items.iter().copied().find(|i| i.id == *start_id) else {
                    *hover_id = None;
                    return vec![Outcome::Preview(Vec::new())];
                };
                let target = select::connector_target_at(ctx.items, world, ctx.camera.zoom)
                    .map(|idx| ctx.items[idx])
                    .filter(|item| item.id != *start_id);
                *hover_id = target.map(|item| item.id.clone());
                vec![Outcome::Preview(vec![build_connector_node(start_item, target, world, ctx, true)])]
            }
            State::Reconnect { original, end, fixed_id, current, hover_id, had_preview } => {
                *current = world;
                *had_preview = true;
                let target = select::connector_target_at(ctx.items, world, ctx.camera.zoom)
                    .map(|idx| ctx.items[idx])
                    .filter(|item| Some(item.id.as_str()) != fixed_id.as_deref());
                *hover_id = target.map(|item| item.id.clone());
                vec![Outcome::Preview(vec![reconnected_node(original, *end, target, world, ctx)])]
            }
            State::CropRegion { original, shape, start_screen, points, from_held } => {
                if screen_dist(p.at, *start_screen) <= TOUCH_DRAG_PX && points.len() == 1 {
                    return Vec::new();
                }
                sample_crop(points, original, *shape, world, *from_held);
                vec![Outcome::CropOutline(transform::crop_outline(original, *shape, points))]
            }
            State::Marquee { start_screen, held_at, dragged, mode, points, base } => {
                if !*dragged {
                    if screen_dist(p.at, *start_screen) <= TOUCH_DRAG_PX {
                        return Vec::new();
                    }
                    *dragged = true;
                    *held_at = None;
                }
                let rect = marquee_rect(points[0], world);
                let outline = match mode {
                    SelectMode::Rect | SelectMode::SmartLasso => Outcome::Marquee(Some(rect)),
                    SelectMode::Ellipse => {
                        let (center, radii) = ellipse_from_rect(rect);
                        let ellipse = (radii[0] > 0.0 && radii[1] > 0.0)
                            .then_some(Marquee::Ellipse { center, radii, rotation: 0.0 });
                        Outcome::ShapedMarquee(ellipse)
                    }
                    SelectMode::Lasso => {
                        sample_contour(points, world, false);
                        Outcome::ShapedMarquee(Some(Marquee::Lasso(points.clone())))
                    }
                };
                // Live selection: the same hit rule as on release, only sent when the set changed.
                let mut sampled = points.clone();
                sample_contour(&mut sampled, world, *mode != SelectMode::Lasso);
                let ids = scope_ids(self.entered_group.as_deref(), ctx, marquee_ids(ctx, *mode, &sampled, base, p.shift));
                let mut outcomes = vec![outline];
                if ids.as_slice() != ctx.selection {
                    outcomes.push(Outcome::Select(ids));
                }
                outcomes
            }
        }
    }

    /// Finish the active gesture, committing changes only when geometry moved.
    pub fn up(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        if let Some(btn) = self.active_button
            && btn != p.button
        {
            return Vec::new();
        }
        self.clear_dragged_group_click(p, ctx);
        self.active_button = None;
        let world = ctx.camera.to_world(p.at);
        let pending_focus = self.pending_focus.take();
        let pending_text_edit = self.pending_text_edit.take();
        let narrow_to = self.narrow_to.take();
        match std::mem::take(&mut self.state) {
            State::Pan { start, coarse_tap: Some(target), dragged: false, .. }
                if screen_dist(p.at, start) <= TOUCH_DRAG_PX =>
            {
                if let Some(PendingFocus::Group { root, members }) = pending_focus {
                    return group_focus_outcomes(ctx, root, members);
                }
                resolve_tap(target, p, ctx)
            }
            State::Idle | State::Pan { .. } | State::Zoom { .. } | State::DragCopyOnly { .. }
            | State::ContinuousSelect { .. } => Vec::new(),
            State::Move { start, start_screen, originals, had_preview, coarse, held_at } => {
                if let Some(at) = held_at && !had_preview && screen_dist(p.at, start_screen) <= TOUCH_DRAG_PX {
                    return vec![Outcome::ContextMenu(at)];
                }
                if !had_preview && screen_dist(p.at, start_screen) <= if coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX } {
                    if let Some(id) = pending_text_edit
                        && ctx.selection == [id.as_str()]
                        && !ctx.read_only && !ctx.crop_mode && !ctx.editing_text && ctx.tool == Tool::Select
                    {
                        return vec![Outcome::BeginEdit(id)];
                    }
                    return match pending_focus {
                        Some(PendingFocus::Item(id)) => vec![Outcome::FocusToggle(id)],
                        Some(PendingFocus::Group { root, members }) => group_focus_outcomes(ctx, root, members),
                        _ => narrow_to.map(|id| vec![Outcome::Select(vec![id])]).unwrap_or_default(),
                    };
                }
                let (dx, dy) = move_delta(p, start, start_screen, &ctx.camera);
                if dx == 0. && dy == 0. {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let mut next = shifted(&originals, dx, dy);
                if self.opts.drag_into_groups {
                    join_groups(&mut next, ctx);
                }
                vec![Outcome::Commit(next)]
            }
            State::Resize { target, handle, start, had_preview } => {
                if world == start {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let next = target.resize(handle, start, world, p, ctx.camera.zoom, ctx.canvas_first, ctx.editing_text);
                if next == target.originals() {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(next)]
            }
            State::ParamHandle { original, kind, start, had_preview } => {
                if world == start {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let local = item_world_to_local(&original, world);
                let mut next = original.clone();
                crate::markup::apply_param_handle_drag(&mut next, kind, local);
                if next == original {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(vec![next])]
            }
            State::Rotate { target, start_angle, had_preview, start_screen, .. } => {
                if !had_preview && start_screen.is_some() { return Vec::new(); }
                let frame = target.frame();
                let angle = angle_to(frame, world);
                if !had_preview && angle == start_angle { return Vec::new(); }
                let next = target.rotate(drag_rotation(frame, start_angle, world, p.shift && !p.alt), p.shift && p.alt);
                if next == target.originals() {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(next)]
            }
            State::Crop { original, edge, start, had_preview } => {
                if !had_preview { return Vec::new(); }
                vec![Outcome::Commit(vec![crop_drag_locked(&original, edge, [world[0]-start[0], world[1]-start[1]], p)])]
            }
            State::CropPan { original, start, had_preview, .. } => {
                if world == start {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let next = transform::crop_pan(&original, [world[0] - start[0], world[1] - start[1]]);
                if next == original {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(vec![next])]
            }
            State::CropZoom { original, start_screen, anchor_world, had_preview, .. } => {
                let dy = p.at[1] - start_screen[1];
                if !had_preview || dy == 0.0 {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let factor = crate::nav::drag_zoom_factor(0.0, dy, &ctx.nav);
                let next = transform::crop_scale(&original, anchor_world, factor, false);
                if next == original {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(vec![next])]
            }
            State::ColorProbe { .. } => vec![Outcome::FinishColorProbe],
            State::CoordProbe { .. } => Vec::new(),
            State::ModDrag { kind, originals, frame, start_screen, had_preview, .. } => {
                if had_preview
                    && let Some(next) = apply_mod_drag(kind, &originals, frame.as_ref(), start_screen, p.at, ctx)
                    && next != originals
                {
                    vec![Outcome::Commit(next)]
                } else if had_preview {
                    vec![Outcome::Preview(Vec::new())]
                } else {
                    Vec::new()
                }
            }
            State::Create { tool, start, end, mut sketch_points, mut smoother, ink, last_pressure, line, zoom, .. } => {
                // Shift first seen on release is ignored: the preview never showed a line.
                // Pointer Events report zero pressure after the pointer is released.
                let pressure = if p.pressure == Some(0.0) {
                    last_pressure
                } else {
                    p.pressure()
                };
                let end = if is_finite_point(world) { world } else { end };
                // A press and release that barely moved is a click, not a drag: it creates nothing and the tool stays.
                if ink.is_none() && smoother.is_none() && !create_dragged(ctx, start, end) {
                    return vec![Outcome::Preview(Vec::new())];
                }
                // `⇧` snaps a straight line to 0/45/90° and a box shape to 1:1 (only once the drag showed it).
                let snapped_end = constrained_end(tool, ctx, start, end, if tool == Tool::Draw { line } else { p.shift });
                if let Some(mut builder) = ink {
                    builder.push(end, p.pressure.filter(|&p| p.is_finite() && p > 0.0).map(|_| pressure));
                    let live = builder.live();
                    let (ink, width, stroke, shadow) = (live.ink, live.width, live.stroke.to_owned(), live.shadow);
                    let (points, pressures) = builder.finish();
                    let mut node = build_create_node(tool, &points, None, ctx, zoom, false);
                    node.ink = Some(ink);
                    node.pressures = Some(pressures);
                    node.stroke_width = width;
                    node.stroke = stroke;
                    node.shadow = shadow;
                    node.stroke_style = ref_editor::StrokeStyle::Solid;
                    node.start_head = None;
                    node.end_head = None;
                    return vec![Outcome::Commit(vec![node]), Outcome::LiveInk];
                }
                if !line && ctx.draw_mode == DrawMode::Sketch {
                    sample_contour(&mut sketch_points, end, false);
                }
                let node = if tool == Tool::Draw && !line {
                    if ctx.draw_mode == DrawMode::Sketch
                        && let Some(shape) = crate::sketch::recognize_at_zoom(&sketch_points, ctx.camera.zoom)
                    {
                        let mut node = build_create_node(Tool::Draw, &sketch_points, None, ctx, zoom, false);
                        crate::edit::apply_recognized_shape(&mut node, shape);
                        if node.kind != Kind::Path
                            && let Some(fill) = ctx.tool_defaults.get(DrawMode::Sketch.slot()).and_then(|d| d.fill_color.as_ref())
                        {
                            node.fill.clone_from(fill);
                        }
                        node
                    } else if let Some(smoother) = smoother.as_mut() {
                        smoother.finish(end, pressure);
                        build_freehand_node(smoother, ctx, zoom, false)
                    } else {
                        build_create_node(tool, &[start, snapped_end], None, ctx, zoom, false)
                    }
                } else {
                    build_create_node(tool, &[start, snapped_end], None, ctx, zoom, false)
                };
                vec![Outcome::Commit(vec![node])]
            }
            State::Erase { last, mut hit, mut cache } => {
                if is_finite_point(world) {
                    erase_mark(ctx, last, world, &mut hit, &mut cache);
                }
                if hit.is_empty() {
                    Vec::new()
                } else {
                    vec![Outcome::Erase(hit.into_iter().map(|n| n.id).collect())]
                }
            }
            State::Connect { start_id, had_preview, .. } => {
                let start_item = ctx.items.iter().copied().find(|i| i.id == start_id);
                let target = select::connector_target_at(ctx.items, world, ctx.camera.zoom)
                    .map(|idx| ctx.items[idx])
                    .filter(|item| item.id != start_id);
                if let (Some(start_item), Some(target)) = (start_item, target) {
                    vec![Outcome::Commit(vec![build_connector_node(start_item, Some(target), world, ctx, false)])]
                } else if had_preview {
                    vec![Outcome::Preview(Vec::new())]
                } else {
                    Vec::new()
                }
            }
            State::Reconnect { original, end, fixed_id, had_preview, .. } => {
                let target = select::connector_target_at(ctx.items, world, ctx.camera.zoom)
                    .map(|idx| ctx.items[idx])
                    .filter(|item| Some(item.id.as_str()) != fixed_id.as_deref());
                if let Some(target) = target {
                    let prev_id = match end {
                        select::ConnectorEnd::Start => original.start_binding.as_deref(),
                        select::ConnectorEnd::End => original.end_binding.as_deref(),
                    };
                    if prev_id == Some(target.id.as_str()) {
                        if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() }
                    } else {
                        vec![Outcome::Commit(vec![reconnected_node(&original, end, Some(target), world, ctx)])]
                    }
                } else if had_preview {
                    vec![Outcome::Preview(Vec::new())]
                } else {
                    Vec::new()
                }
            }
            State::CropRegion { original, shape, start_screen, mut points, from_held } => {
                let mut outcomes = vec![Outcome::CropOutline(None)];
                if (ctx.crop_mode || from_held)
                    && (from_held || ctx.selection == [original.id.as_str()])
                    && !ctx.read_only
                    && (points.len() > 1 || screen_dist(p.at, start_screen) > TOUCH_DRAG_PX)
                    && let Some(&current) = ctx.items.iter().find(|i| i.id == original.id && !i.locked && transform::crop_capable(i))
                {
                    sample_crop(&mut points, &original, shape, world, from_held);
                    if from_held {
                        clamp_crop_points(&mut points, current);
                    }
                    if let Some(next) = transform::crop_region(current, shape, &points)
                        && next != *current
                    {
                        outcomes.push(Outcome::Commit(vec![next]));
                    }
                }
                outcomes
            }
            State::Marquee { start_screen, held_at, dragged, mode, mut points, base } => {
                if let Some(at) = held_at && !dragged && screen_dist(p.at, start_screen) <= TOUCH_DRAG_PX {
                    return vec![Outcome::ContextMenu(at)];
                }
                if !dragged
                    && screen_dist(p.at, start_screen) <= MOUSE_DRAG_PX
                    && let Some(PendingFocus::Group { root, members }) = pending_focus
                {
                    return group_focus_outcomes(ctx, root, members);
                }
                let mut outcomes = vec![clear_marquee(mode)];
                if let Some(frame) = self.frame_click.take()
                    && !p.shift
                    && screen_dist(p.at, start_screen) <= MOUSE_DRAG_PX
                {
                    // A click on a frame's empty interior selects the frame.
                    outcomes.push(Outcome::Select(vec![frame]));
                    return outcomes;
                }
                sample_contour(&mut points, world, mode != SelectMode::Lasso);
                let ids = scope_ids(self.entered_group.as_deref(), ctx, marquee_ids(ctx, mode, &points, &base, p.shift));
                if ids.as_slice() != ctx.selection {
                    outcomes.push(Outcome::Select(ids));
                }
                outcomes
            }
        }
    }

    /// Handle a coarse-pointer hold (`Event::PointerHold`) after the pointer stayed still past the hold threshold.
    ///
    /// Active only when `ctx.coarse` is `true` and editing is permitted (Select tool, not read-only,
    /// crop mode, or text editing). Holding on an item selects it and arms a move; holding on empty
    /// canvas arms a marquee; lifting after a hold without dragging emits [`Outcome::ContextMenu`].
    pub fn hold(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        if !ctx.coarse || ctx.read_only || ctx.crop_mode || ctx.editing_text || ctx.tool != Tool::Select {
            return Vec::new();
        }
        let can_hold = matches!(
            self.state,
            State::Pan { coarse_tap: Some(_), dragged: false, .. }
                | State::Move { coarse: true, had_preview: false, .. }
        );
        if !can_hold {
            return Vec::new();
        }
        self.group_click = None;
        let world = ctx.camera.to_world(p.at);
        let hit = select::hit_at(ctx.items, world, ctx.camera.zoom);
        if let Some(mut ids) = fill_press_target(ctx, world, hit.map(|idx| ctx.items[idx])) {
            // A hold inside the selected group's own frame keeps that group when its frame outranks the
            // fill under the pointer: an outer group's fill covering a selected nested child group must
            // not reset the selection to the outer group, but a fill drawn above it still wins.
            if selected_group_frame_holds(ctx, world, hit.map(|idx| ctx.items[idx])) {
                ids = ctx.selection.to_vec();
            }
            let mut outcomes = Vec::new();
            if !same_set(ctx.selection, &ids) {
                outcomes.push(Outcome::Select(ids.clone()));
            }
            let originals = unlocked_originals(&ids, ctx, self.entered_group.as_deref());
            if !originals.is_empty() {
                self.state = State::Move {
                    start: world,
                    start_screen: p.at,
                    originals,
                    had_preview: false,
                    coarse: true,
                    held_at: Some(p.at),
                };
            }
            return outcomes;
        }
        if let Some(idx) = hit {
            let item = ctx.items[idx];
            let mut outcomes = Vec::new();
            let next_selection = if ctx.selection.iter().any(|id| id == &item.id) {
                ctx.selection.to_vec()
            } else {
                let group_ids = group_ids_for(item, ctx, self.entered_group.as_deref());
                outcomes.push(Outcome::Select(group_ids.clone()));
                group_ids
            };
            let originals = unlocked_originals(&next_selection, ctx, self.entered_group.as_deref());
            self.state = State::Move {
                start: world,
                start_screen: p.at,
                originals,
                had_preview: false,
                coarse: true,
                held_at: Some(p.at),
            };
            return outcomes;
        }
        self.state = State::Marquee {
            start_screen: p.at,
            held_at: Some(p.at),
            dragged: false,
            mode: ctx.select_mode,
            points: vec![world],
            base: ctx.selection.to_vec(),
        };
        Vec::new()
    }

    /// Finish an active held-letter gesture immediately when its key is released,
    /// even if the pointer is stationary.
    pub fn finish_held_key(&mut self, ch: char, ctx: &Ctx) -> Vec<Outcome> {
        let ch = ch.to_ascii_lowercase();
        let matches_state = matches!(
            (ch, &self.state),
            ('c', State::CropRegion { from_held: true, .. })
                | ('v', State::CropZoom { .. } | State::CropPan { .. })
                | ('s', State::ColorProbe { .. })
                | ('d', State::CoordProbe { .. })
        );
        if !matches_state {
            return Vec::new();
        }
        self.active_button = None;
        self.pending_focus = None;
        match std::mem::take(&mut self.state) {
            State::CropRegion { original, shape, mut points, from_held: true, .. } => {
                let mut outcomes = vec![Outcome::CropOutline(None)];
                if !ctx.read_only
                    && points.len() > 1
                    && let Some(&current) = ctx.items.iter().find(|i| i.id == original.id && !i.locked && transform::crop_capable(i))
                {
                    clamp_crop_points(&mut points, current);
                    if let Some(next) = transform::crop_region(current, shape, &points)
                        && next != *current
                    {
                        outcomes.push(Outcome::Commit(vec![next]));
                    }
                }
                outcomes
            }
            State::CropZoom { original, start_screen, anchor_world, last_screen, had_preview } => {
                let dy = last_screen[1] - start_screen[1];
                if !had_preview || dy == 0.0 {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let factor = crate::nav::drag_zoom_factor(0.0, dy, &ctx.nav);
                let next = transform::crop_scale(&original, anchor_world, factor, false);
                if next == original {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(vec![next])]
            }
            State::CropPan { original, start, last_world, had_preview } => {
                if last_world == start {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let next = transform::crop_pan(&original, [last_world[0] - start[0], last_world[1] - start[1]]);
                if next == original {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(vec![next])]
            }
            State::ColorProbe { .. } => vec![Outcome::FinishColorProbe],
            State::CoordProbe { .. } => Vec::new(),
            _ => Vec::new(),
        }
    }

    /// Abort the active gesture and drop any live preview or marquee.
    pub fn cancel(&mut self) -> Vec<Outcome> {
        self.active_button = None;
        self.group_click = None;
        self.group_frame_click = None;
        self.pending_focus = None;
        self.pending_text_edit = None;
        self.narrow_to = None;
        match std::mem::take(&mut self.state) {
            State::Idle | State::DragCopyOnly { .. } | State::ColorProbe { .. } | State::CoordProbe { .. }
            | State::ContinuousSelect { .. } => Vec::new(),
            State::Create { ink: Some(_), .. } => vec![Outcome::LiveInk],
            State::Pan { .. } | State::Zoom { .. } | State::Move { .. } | State::Resize { .. }
            | State::ParamHandle { .. } | State::Rotate { .. } | State::Crop { .. } | State::CropPan { .. }
            | State::CropZoom { .. } | State::ModDrag { .. }
            | State::Create { .. } | State::Connect { .. } | State::Reconnect { .. } | State::Erase { .. } => {
                vec![Outcome::Preview(Vec::new())]
            }
            State::Marquee { mode, base, .. } => vec![clear_marquee(mode), Outcome::Select(base), Outcome::Preview(Vec::new())],
            State::CropRegion { .. } => vec![Outcome::CropOutline(None)],
        }
    }

    pub(crate) fn is_color_probe(&self) -> bool {
        matches!(self.state, State::ColorProbe { .. })
    }

    pub(crate) fn is_held_crop_region(&self) -> bool {
        matches!(self.state, State::CropRegion { from_held: true, .. })
    }

    /// Whether a pointer drag gesture is currently in progress.
    pub fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// The pointer button that started the active gesture, if any.
    pub fn active_button(&self) -> Option<Button> {
        self.active().then_some(self.active_button).flatten()
    }

    pub(crate) fn is_moving(&self) -> bool {
        matches!(self.state, State::Move { .. })
    }

    /// Whether a real transform drag is running: the pointer passed the drag slop and a move, resize,
    /// rotate, crop or modifier preview exists. A plain press that only armed the gesture is not a drag.
    pub(crate) fn transform_dragging(&self) -> bool {
        match &self.state {
            State::Move { had_preview, .. }
            | State::Resize { had_preview, .. }
            | State::Rotate { had_preview, .. }
            | State::Crop { had_preview, .. }
            | State::CropPan { had_preview, .. }
            | State::CropZoom { had_preview, .. }
            | State::ModDrag { had_preview, .. }
            | State::ParamHandle { had_preview, .. } => *had_preview,
            _ => false,
        }
    }

    /// Whether a non-mutating copy-only item drag is armed (`read_only` board or locked selection).
    pub fn is_drag_copy_only(&self) -> bool {
        matches!(self.state, State::DragCopyOnly { .. })
    }

    /// Snapshot of an active item drag (`State::Move` or `State::DragCopyOnly`) for cross-board copy hand-off.
    pub fn item_drag_info(&self) -> Option<ItemDragInfo> {
        match &self.state {
            State::Move { start_screen, had_preview, .. } => Some(ItemDragInfo {
                start_screen: *start_screen,
                past_slop: *had_preview,
                copy_only: false,
            }),
            State::DragCopyOnly { start_screen, dragged, .. } => Some(ItemDragInfo {
                start_screen: *start_screen,
                past_slop: *dragged,
                copy_only: true,
            }),
            _ => None,
        }
    }

    /// Single-item resize post-processing snaps and refits an individual item.
    pub(crate) fn is_resizing_item(&self) -> bool {
        matches!(self.state, State::Resize { target: TransformTarget::Item(_), .. })
    }

    /// Whether the active resize drag re-wraps a note or text (single-item resize without keeping
    /// its ratio); Shift-resized text and group resizes scale their type instead.
    pub(crate) fn is_rewrap_resize(&self, shift: bool, canvas_first: bool, editing_text: bool) -> bool {
        match &self.state {
            State::Resize { target: TransformTarget::Item(item), .. } => {
                crate::resize::rewraps_text_for(item, shift, canvas_first, editing_text)
            }
            _ => false,
        }
    }

    /// A double-click press is waiting for its release to focus an item.
    pub(crate) fn focus_pending(&self) -> bool {
        self.pending_focus.is_some()
    }

    pub(crate) fn clear_group_click(&mut self) {
        self.group_click = None;
        self.group_frame_click = None;
    }

    fn clear_dragged_group_click(&mut self, p: &Pointer, ctx: &Ctx) {
        let slop = if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX };
        if self.active_button.is_some()
            && self.group_click.as_ref().is_some_and(|(_, start)| screen_dist(p.at, *start) > slop)
        {
            self.group_click = None;
        }
        if self.active_button.is_some()
            && self
                .group_frame_click
                .as_ref()
                .is_some_and(|(_, start)| screen_dist(p.at, *start) > slop)
        {
            self.group_frame_click = None;
        }
    }

    pub(crate) fn is_rotating(&self) -> bool {
        matches!(self.state, State::Rotate { .. })
    }

    pub(crate) fn connector_hover_target(&self) -> Option<&str> {
        match &self.state {
            State::Connect { hover_id, .. } | State::Reconnect { hover_id, .. } => hover_id.as_deref(),
            _ => None,
        }
    }
}

impl Gesture {
    /// Copy the settings the recognizer follows (`dragIntoGroups`, `doubleClickEmptyToOpen`).
    /// `Core` calls it when settings load or change (wiring in `lib.rs`, outside this task's files).
    #[allow(dead_code)]
    pub(crate) fn sync_settings(&mut self, settings: &crate::settings::Settings) {
        use crate::settings::Value;
        let flag = |key: &str, default: bool| match settings.get(key) {
            Some(Value::Bool(on)) => *on,
            _ => default,
        };
        let defaults = GestureOpts::default();
        self.opts = GestureOpts {
            drag_into_groups: flag("dragIntoGroups", defaults.drag_into_groups),
            double_click_empty_to_open: flag("doubleClickEmptyToOpen", defaults.double_click_empty_to_open),
        };
    }

    /// The locked group the user entered by double-clicking it, if any.
    pub fn entered_group(&self) -> Option<&str> {
        self.entered_group.as_deref()
    }

    /// Leave the entered group (Escape, board switch).
    pub fn leave_group(&mut self) {
        self.entered_group = None;
    }

    /// Whether a double-click press on the empty canvas should open a file (`doubleClickEmptyToOpen`).
    pub fn opens_on_empty_double_click(&self, p: &Pointer, ctx: &Ctx) -> bool {
        self.opts.double_click_empty_to_open
            && p.clicks == 2
            && p.button == Button::Left
            && !p.shift && !p.alt && !p.cmd && !p.ctrl
            && ctx.tool == Tool::Select
            && !ctx.crop_mode && !ctx.editing_text
            && select::hit_any_at(ctx.items, ctx.camera.to_world(p.at), ctx.camera.zoom).is_none()
            && fill_press_target(ctx, ctx.camera.to_world(p.at), None).is_none()
    }
}

/// Group ids from `group` up to its outermost ancestor (cycle-safe).
pub(crate) use crate::doc::group_chain;

/// The group a press on `item` acts on: the outermost one, or inside `entered` the one just below it.
/// `None` when the item is ungrouped or is a direct child of `entered`.
fn scoped_group<'a>(item: &'a Node, ctx: &'a Ctx, entered: Option<&str>) -> Option<&'a str> {
    let chain = group_chain(ctx.groups, item.group.as_deref()?);
    match entered.and_then(|e| chain.iter().position(|g| *g == e)) {
        Some(0) => None,
        Some(at) => Some(chain[at - 1]),
        None => chain.last().copied(),
    }
}

/// Whether `item` lies inside the entered group (at any depth).
fn inside_group(item: &Node, ctx: &Ctx, entered: &str) -> bool {
    item.group.as_deref().is_some_and(|g| group_chain(ctx.groups, g).contains(&entered))
}

/// The outermost locked group on `item`'s chain that still guards it, if any.
fn locked_scope_group<'a>(item: &'a Node, ctx: &'a Ctx, entered: Option<&str>) -> Option<&'a str> {
    locked_scope(ctx.groups, item, entered)
}

/// The outermost locked group on `item`'s chain that still guards it, if any (no `Ctx` needed, so the
/// core's overlays and the scene builder apply the same rule as gestures).
///
/// Groups at or above the entered group are open (double-click drilled through them), so only groups
/// below it lock; a locked child group inside an entered one still locks its members (`#90`).
pub(crate) fn locked_scope<'a>(
    groups: &'a BTreeMap<String, Group>,
    item: &Node,
    entered: Option<&str>,
) -> Option<&'a str> {
    let chain = group_chain(groups, item.group.as_deref()?);
    let open = entered.filter(|e| chain.contains(e));
    for id in chain.iter().rev() {
        if open.is_some_and(|e| crate::doc::in_group_subtree(groups, e, id)) {
            continue;
        }
        if let Some((key, group)) = groups.get_key_value(*id)
            && group.locked
        {
            return Some(key.as_str());
        }
    }
    None
}

/// Every item in `group`'s subtree, its child groups included.
fn group_subtree_ids(ctx: &Ctx, group: &str) -> Vec<String> {
    ctx.items
        .iter()
        .filter(|i| i.group.as_deref().is_some_and(|g| crate::doc::in_group_subtree(ctx.groups, g, group)))
        .map(|i| i.id.clone())
        .collect()
}

/// The ids a press on `item` selects while `entered` is open: the item itself when it is a direct
/// child, else every item of the child group it belongs to.
fn entered_ids(item: &Node, ctx: &Ctx, entered: &str) -> Vec<String> {
    match scoped_group(item, ctx, Some(entered)) {
        None => vec![item.id.clone()],
        Some(child) => group_subtree_ids(ctx, child),
    }
}

/// `dragIntoGroups`: give each moved ungrouped item whose centre lands inside another group's frame
/// that group (the smallest such frame). Items already grouped keep their group.
fn join_groups(moved: &mut [Node], ctx: &Ctx) {
    let moving: HashSet<&str> = moved.iter().map(|n| n.id.as_str()).collect();
    let frames: Vec<(String, Node)> = ctx
        .groups
        .keys()
        .filter(|gid| !gid.starts_with(crate::attach::PREFIX))
        .filter_map(|gid| {
            let members: Vec<&Node> = ctx
                .items
                .iter()
                .copied()
                .filter(|i| !moving.contains(i.id.as_str()) && i.group.as_deref().is_some_and(|g| group_chain(ctx.groups, g).contains(&gid.as_str())))
                .collect();
            (!members.is_empty()).then(|| (gid.clone(), transform::group_frame(members.into_iter())))
        })
        .collect();
    for node in moved.iter_mut().filter(|n| n.group.is_none() && n.kind != Kind::Connector) {
        let [cx, cy] = transform::center(node);
        let inside = |f: &Node| cx >= f.x && cx <= f.x + f.width && cy >= f.y && cy <= f.y + f.height;
        if let Some((gid, _)) = frames
            .iter()
            .filter(|(_, f)| inside(f))
            .min_by(|(_, a), (_, b)| (a.width * a.height).total_cmp(&(b.width * b.height)))
        {
            node.group = Some(gid.clone());
        }
    }
}

/// Whether any of `nodes` belongs to a locked group (`#84`) outside the entered group: such a group
/// transforms only through a hierarchy selection (`#90`), never by canvas handles or drags.
fn in_locked_group(nodes: &[Node], ctx: &Ctx, entered: Option<&str>) -> bool {
    nodes.iter().any(|n| locked_scope_group(n, ctx, entered).is_some())
}

/// The selection after a continuous select (`add`) / deselect pass over `world`, when it changes.
fn continuous_select_at(ctx: &Ctx, world: [f64; 2], add: bool) -> Option<Outcome> {
    let idx = select::hit_at(ctx.items, world, ctx.camera.zoom)?;
    let id = &ctx.items[idx].id;
    let present = ctx.selection.contains(id);
    if add == present {
        return None;
    }
    let mut next = ctx.selection.to_vec();
    if add {
        next.push(id.clone());
    } else {
        next.retain(|s| s != id);
    }
    Some(Outcome::Select(next))
}

fn rotate_state(target: TransformTarget, edge: RotateEdge, world: [f64; 2], pointer: [f64; 2]) -> State {
    State::Rotate {
        start_angle: angle_to(target.frame(), world),
        rotation: target.frame().rotation,
        target,
        edge,
        pointer,
        had_preview: false,
        start_screen: None,
    }
}

fn angle_to(frame: &Node, world: [f64; 2]) -> f64 {
    let [cx, cy] = transform::center(frame);
    (world[1] - cy).atan2(world[0] - cx)
}

fn drag_rotation(frame: &Node, start_angle: f64, world: [f64; 2], snap: bool) -> f64 {
    let rotation = frame.rotation + (angle_to(frame, world) - start_angle).to_degrees();
    if snap { (rotation / 15.).round() * 15. } else { rotation }
}

/// PureRef `⇧` while drawing: a straight pen line or line shape snaps to the nearest 45° keeping its
/// length; a rectangle, ellipse or frame becomes 1:1 (the longer side wins). Other tools are unchanged.
fn constrained_end(tool: Tool, ctx: &Ctx, start: [f64; 2], end: [f64; 2], shift: bool) -> [f64; 2] {
    if !shift {
        return end;
    }
    let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
    let is_line = tool == Tool::Draw || (tool == Tool::Rectangle && ctx.shape_tool.is_line());
    if is_line {
        let len = dx.hypot(dy);
        let step = std::f64::consts::FRAC_PI_4;
        let angle = (dy.atan2(dx) / step).round() * step;
        return [start[0] + len * angle.cos(), start[1] + len * angle.sin()];
    }
    if matches!(tool, Tool::Rectangle | Tool::Ellipse | Tool::Frame) {
        let side = dx.abs().max(dy.abs());
        let sign = |v: f64| if v < 0. { -1. } else { 1. };
        return [start[0] + side * sign(dx), start[1] + side * sign(dy)];
    }
    end
}

/// A crop-gizmo handle drag; `⇧` keeps the crop's on-board aspect ratio and `⇧⌥` makes it square.
/// Side handles drive the other side about the crop's centre; corners keep the opposite corner.
fn crop_drag_locked(item: &Node, edge: usize, delta: [f64; 2], p: &Pointer) -> Node {
    let next = transform::crop_drag(item, edge, delta);
    if !p.shift || !(item.width > 0. && item.height > 0.) {
        return next;
    }
    const FULL: [f64; 4] = [0., 0., 1., 1.];
    let c0 = item.crop.unwrap_or(FULL);
    let c1 = next.crop.unwrap_or(FULL);
    if !(c0[2] > 0. && c0[3] > 0.) {
        return next;
    }
    let ratio = if p.alt { 1. } else { item.width / item.height };
    // World units per source unit: the visible frame shows exactly the crop rect.
    let (px, py) = (item.width / c0[2], item.height / c0[3]);
    let (mut w, mut h) = (c1[2] * px, c1[3] * py);
    match edge {
        0 | 2 => h = w / ratio,
        1 | 3 => w = h * ratio,
        _ if w / h > ratio => h = w / ratio,
        _ => w = h * ratio,
    }
    // Per axis: the side the handle does not move is the anchor (from the handle and flips, never from
    // the clamped result, which can sit on the anchor); an axis no handle moved stays centred.
    let axis = |lo0: f64, len0: f64, moved: bool, moves_low: bool| -> (Option<f64>, f64) {
        if !moved {
            return (None, lo0 + len0 / 2.);
        }
        if moves_low { (Some(lo0 + len0), -1.) } else { (Some(lo0), 1.) }
    };
    let (moves_x, moves_y) = (edge != 1 && edge != 3, edge != 0 && edge != 2);
    let ax = axis(c0[0], c0[2], moves_x, matches!(edge, 0 | 4 | 7) != item.flip_x);
    let ay = axis(c0[1], c0[3], moves_y, matches!(edge, 1 | 4 | 5) != item.flip_y);
    // Largest length that still fits the source on each axis.
    let room = |(anchor, at): (Option<f64>, f64)| match anchor {
        Some(a) if at > 0. => 1. - a,
        Some(a) => a,
        None => 2. * at.min(1. - at),
    };
    let (mut cw, mut ch) = (w / px, h / py);
    let k = (room(ax) / cw).min(room(ay) / ch).min(1.);
    if !(k.is_finite() && k > 0.) {
        return next;
    }
    (cw, ch) = (cw * k, ch * k);
    let place = |(anchor, at): (Option<f64>, f64), len: f64| match anchor {
        Some(a) if at > 0. => a,
        Some(a) => a - len,
        None => at - len / 2.,
    };
    let rect = [place(ax, cw), place(ay, ch), cw, ch];
    transform::set_crop_box(item, rect)
}

/// Apply the `trackpadGestures` setting to a wheel event: `trackpad` treats the scroll as precise
/// trackpad input (pans), `mouse` as a notched wheel (zooms); `auto` keeps the detected `precise`.
pub fn with_trackpad_setting(w: Wheel, mode: &str) -> Wheel {
    match mode {
        "trackpad" => Wheel { precise: true, ..w },
        "mouse" => Wheel { precise: false, ..w },
        _ => w,
    }
}

/// Apply wheel zoom or pan using `scene.ts` and `navigation.ts::wheelIntent` rules.
pub fn wheel(w: &Wheel, camera: Camera, setting: &str) -> Camera {
    wheel_nav(w, camera, setting, false)
}

/// Like [`wheel`], with `invert` flipping the zoom direction.
pub fn wheel_nav(w: &Wheel, camera: Camera, setting: &str, invert: bool) -> Camera {
    let unit = if w.lines { 16.0 } else { 1.0 };
    let is_zoom = w.ctrl || (!w.precise && !w.shift && setting != "pan" && w.dx == 0.0);
    if is_zoom {
        let delta = (w.dy * unit).clamp(-200.0, 200.0) * if invert { -1.0 } else { 1.0 };
        let factor = (-delta * if w.ctrl { 0.01 } else { 0.0025 }).exp();
        camera.zoom_at(w.at, camera.zoom * factor)
    } else {
        Camera {
            x: camera.x - w.dx * unit,
            y: camera.y - w.dy * unit,
            zoom: camera.zoom,
            flip_x: camera.flip_x,
        }
    }
}

fn sample_contour(points: &mut Vec<[f64; 2]>, point: [f64; 2], line: bool) {
    if line {
        points.truncate(1);
    }
    if !line && points.last() == Some(&point) {
        return;
    }
    if points.len() == MAX_POINTER_SAMPLES {
        thin_samples(points);
    }
    points.push(point);
}

fn thin_samples<T>(samples: &mut Vec<T>) {
    let last = samples.len() - 1;
    let mut index = 0;
    samples.retain(|_| {
        let keep = index % 2 == 0 || index == last;
        index += 1;
        keep
    });
}

/// Mark the strokes the eraser touches between `a` and `b`; true when a new one was marked.
fn erase_mark(ctx: &Ctx, a: [f64; 2], b: [f64; 2], hit: &mut Vec<Node>, cache: &mut select::EraseCache) -> bool {
    let mut marked = false;
    for index in select::erase_hits(ctx.items, a, b, ctx.camera.zoom, &ctx.erase_pinned, cache) {
        let item = ctx.items[index];
        if !hit.iter().any(|n| n.id == item.id) {
            hit.push(item.clone());
            marked = true;
        }
    }
    marked
}

/// The marked strokes as the preview shows them: faded to a quarter of their opacity.
fn faded(hit: &[Node]) -> Vec<Node> {
    hit.iter().map(|n| Node { opacity: n.opacity * 0.25, ..n.clone() }).collect()
}

fn is_finite_point(p: [f64; 2]) -> bool {
    p.iter().all(|v| v.is_finite())
}

fn start_ink(world: [f64; 2], p: &Pointer, ctx: &Ctx, serial: u64) -> Option<crate::ink::InkBuilder> {
    use crate::ink::{BuildOpts, InkBuilder, MAX_POINTS, MAX_UNRETAINED_POINTS};
    use ref_editor::{LineEnd, StrokeStyle};

    if world.iter().any(|v| v.abs() > 1e8) {
        return None;
    }
    let defaults = ctx.tool_defaults.get(DrawMode::Pen.slot());
    if defaults.is_some_and(|d| {
        d.stroke_style != StrokeStyle::Solid || d.start_head != LineEnd::None || d.end_head != LineEnd::None
    }) {
        return None;
    }
    let stroke = defaults.and_then(|d| d.stroke_color.as_deref())
        .or_else(|| (!ctx.pen_color.is_empty()).then_some(ctx.pen_color))
        .unwrap_or(crate::theme::ACCENT_DEFAULT_HEX);
    let shadow = defaults.is_some_and(|d| d.shadow);
    let width = defaults.map_or(ctx.pen_width, |d| d.stroke_width);
    let width = if width.is_finite() && width > 0.0 { width } else { 2.0 };
    let retained = !shadow && crate::theme::parse_hex_rgba(stroke).is_some_and(|rgba| rgba & 255 == 255);
    let (ink, streamline) = defaults.map_or_else(crate::ink::PenPreset::default, |d| d.pen_preset).params();
    let opts = BuildOpts {
        streamline,
        size: (width * crate::tool::spawn_scale(ctx.camera.zoom)).clamp(0.5, 4096.0),
        min_step: 0.75 / ctx.camera.zoom,
        ink,
        retained,
        max_points: if retained { MAX_POINTS } else { MAX_UNRETAINED_POINTS },
    };
    let mut builder = InkBuilder::new(world, p.pressure.filter(|v| v.is_finite()).map(|_| p.pressure()), opts);
    builder.set_style(serial, stroke.to_owned(), shadow);
    Some(builder)
}

/// The smoother only holds finite samples, so a node built from it never carries NaN.
/// A single accepted sample becomes a dot.
fn build_freehand_node(
    smoother: &crate::sketch::IncrementalSmoother,
    ctx: &Ctx,
    zoom: f64,
    preview: bool,
) -> Node {
    let mut node = build_create_node(Tool::Draw, smoother.points(), smoother.bounds(), ctx, zoom, preview);
    apply_freehand_pressures(&mut node, smoother.pressure_slice(), ctx);
    node
}

fn apply_freehand_pressures(node: &mut Node, pressures: Option<&[u8]>, ctx: &Ctx) {
    let pressures = pressures.filter(|p| {
        ctx.draw_mode == DrawMode::Pen
            && node.stroke_style == ref_editor::StrokeStyle::Solid
            && node.heads() == [ref_editor::LineEnd::None; 2]
            && p.len() == node.points.len()
    });
    match (&mut node.pressures, pressures) {
        (Some(current), Some(next)) => {
            current.clear();
            current.extend_from_slice(next);
        }
        (slot, next) => *slot = next.map(<[u8]>::to_vec),
    }
    if node.pressures.is_some() {
        node.start_head = None;
        node.end_head = None;
    }
}

/// Last freehand preview node plus what it was built from, so the next preview only
/// re-translates the smoother's live tail instead of the whole stroke.
#[derive(Clone, Debug)]
pub(crate) struct FreehandPreview {
    node: Node,
    origin: [f64; 2],
    prefix_epoch: u64,
    settled_len: usize,
    /// Points re-translated by the last refresh (deterministic work measure for tests).
    #[cfg(test)]
    last_translated: usize,
}

fn refresh_freehand_preview(
    cache: &mut Option<FreehandPreview>,
    smoother: &crate::sketch::IncrementalSmoother,
    ctx: &Ctx,
    zoom: f64,
) -> Node {
    let points = smoother.points();
    let bounds = smoother.bounds();
    let reusable = match (cache.as_ref(), bounds) {
        (Some(c), Some([min_x, min_y, ..])) => {
            c.origin == [min_x, min_y]
                && c.prefix_epoch == smoother.prefix_epoch()
                && c.settled_len <= smoother.settled_len()
                && c.settled_len <= c.node.points.len()
                && points.len() >= 2
                && c.node.points.len() >= 2
                && c.node.pressures.is_some() == smoother.pressure_slice().is_some()
        }
        _ => false,
    };
    if let (true, Some(c), Some([min_x, min_y, max_x, max_y])) = (reusable, cache.as_mut(), bounds) {
        let from = c.settled_len;
        c.node.points.truncate(from);
        c.node.points.extend(points[from..].iter().map(|p| [p[0] - min_x, p[1] - min_y]));
        c.node.width = (max_x - min_x).max(1.0);
        c.node.height = (max_y - min_y).max(1.0);
        match (c.node.pressures.as_mut(), smoother.pressure_slice()) {
            (Some(current), Some(next)) if next.len() == c.node.points.len() && from <= current.len() => {
                current.truncate(from);
                current.extend_from_slice(&next[from..]);
            }
            _ => apply_freehand_pressures(&mut c.node, smoother.pressure_slice(), ctx),
        }
        c.settled_len = smoother.settled_len();
        #[cfg(test)]
        {
            c.last_translated = points.len() - from;
        }
        return c.node.clone();
    }
    let node = build_freehand_node(smoother, ctx, zoom, true);
    *cache = bounds.map(|[min_x, min_y, ..]| FreehandPreview {
        node: node.clone(),
        origin: [min_x, min_y],
        prefix_epoch: smoother.prefix_epoch(),
        settled_len: smoother.settled_len(),
        #[cfg(test)]
        last_translated: points.len(),
    });
    node
}

fn move_delta(p: &Pointer, start: [f64; 2], start_screen: [f64; 2], camera: &Camera) -> (f64, f64) {
    if p.shift && !p.space {
        let sdx = p.at[0] - start_screen[0];
        let sdy = p.at[1] - start_screen[1];
        let locked_screen = if sdx.abs() >= sdy.abs() {
            [p.at[0], start_screen[1]]
        } else {
            [start_screen[0], p.at[1]]
        };
        let world = camera.to_world(locked_screen);
        return (world[0] - start[0], world[1] - start[1]);
    }
    let world = camera.to_world(p.at);
    (world[0] - start[0], world[1] - start[1])
}

fn opacity_percent(nodes: &[Node]) -> u8 {
    if nodes.is_empty() {
        return 100;
    }
    let avg = nodes.iter().map(|n| n.opacity.clamp(0.0, 1.0)).sum::<f64>() / nodes.len() as f64;
    (avg * 100.0).round().clamp(0.0, 100.0) as u8
}

fn apply_mod_drag(
    kind: ModDragKind,
    originals: &[Node],
    frame: Option<&Node>,
    start_screen: [f64; 2],
    pointer: [f64; 2],
    ctx: &Ctx,
) -> Option<Vec<Node>> {
    match kind {
        ModDragKind::Flip => {
            let dx = pointer[0] - start_screen[0];
            let dy = pointer[1] - start_screen[1];
            if dx.abs().max(dy.abs()) <= FLIP_DRAG_PX {
                return None;
            }
            let horizontal = dx.abs() >= dy.abs();
            let next = if originals.len() == 1 {
                vec![transform::flip(&originals[0], horizontal)]
            } else {
                let pivot = frame
                    .map(transform::center)
                    .unwrap_or_else(|| transform::center(&transform::group_frame(originals.iter())));
                originals.iter().map(|n| transform::flip_about(n, pivot, horizontal)).collect()
            };
            Some(next)
        }
        ModDragKind::Opacity => {
            let delta = (pointer[0] - start_screen[0]) / OPACITY_DRAG_PX;
            let next = originals
                .iter()
                .map(|orig| {
                    let mut n = orig.clone();
                    n.opacity = (orig.opacity + delta).clamp(0.0, 1.0);
                    n
                })
                .collect();
            Some(next)
        }
        ModDragKind::Scale => {
            let dx = pointer[0] - start_screen[0];
            let dy = pointer[1] - start_screen[1];
            let factor = crate::nav::drag_zoom_factor(dx, dy, &ctx.nav);
            let fallback;
            let frame = match frame {
                Some(f) => f,
                None => {
                    fallback = transform::group_frame(originals.iter());
                    &fallback
                }
            };
            Some(resize::scale_group_about_center(frame, originals, factor, ctx.camera.zoom))
        }
    }
}

fn crop_uv_clamped(item: &Node, world: [f64; 2], clamp_to_crop: bool) -> [f64; 2] {
    let uv = transform::crop_uv(item, world);
    if clamp_to_crop
        && let Some([cx, cy, cw, ch]) = item.crop
    {
        [uv[0].clamp(cx, (cx + cw).min(1.0)), uv[1].clamp(cy, (cy + ch).min(1.0))]
    } else {
        [uv[0].clamp(0.0, 1.0), uv[1].clamp(0.0, 1.0)]
    }
}

fn clamp_crop_points(points: &mut [[f64; 2]], item: &Node) {
    if let Some([cx, cy, cw, ch]) = item.crop {
        let max_x = (cx + cw).min(1.0);
        let max_y = (cy + ch).min(1.0);
        for pt in points {
            pt[0] = pt[0].clamp(cx, max_x);
            pt[1] = pt[1].clamp(cy, max_y);
        }
    }
}

fn sample_crop(points: &mut Vec<[f64; 2]>, item: &Node, shape: CropShape, world: [f64; 2], clamp_to_crop: bool) {
    let uv = crop_uv_clamped(item, world, clamp_to_crop);
    sample_contour(points, uv, shape != CropShape::Lasso);
}

fn clear_marquee(mode: SelectMode) -> Outcome {
    match mode {
        SelectMode::Rect | SelectMode::SmartLasso => Outcome::Marquee(None),
        SelectMode::Ellipse | SelectMode::Lasso => Outcome::ShapedMarquee(None),
    }
}

fn ellipse_from_rect([x, y, width, height]: [f64; 4]) -> ([f64; 2], [f64; 2]) {
    let radii = [width / 2.0, height / 2.0];
    ([x + radii[0], y + radii[1]], radii)
}

fn build_connector_node(
    start_item: &Node,
    target_item: Option<&Node>,
    pointer_world: [f64; 2],
    ctx: &Ctx,
    preview: bool,
) -> Node {
    let max_z = ctx.items.iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.0);
    let mut node = crate::tool::place(Tool::Connector, [0.0, 0.0], ctx.camera.zoom, 0)
        .unwrap_or_else(|| panic!("tool template"));
    if preview {
        node.id = PREVIEW_CREATE_ID.into();
    }
    node.z = max_z + 1.0;
    node.start_binding = Some(start_item.id.clone());
    node.end_binding = target_item.map(|item| item.id.clone());
    let gap = crate::markup::connector_gap(ctx.camera.zoom);
    let (a, b) = if let Some(target) = target_item {
        crate::markup::resolve_connector_endpoints(start_item, target, gap)
    } else {
        let a = crate::markup::connector_boundary_point(start_item, pointer_world, gap);
        (a, pointer_world)
    };
    crate::markup::set_connector_segment(&mut node, a, b);
    crate::tool::stamp_defaults(
        &mut node,
        Tool::Connector,
        ctx.shape_tool,
        ctx.draw_mode,
        ctx.camera.zoom,
        ctx.tool_defaults,
    );
    node
}

fn reconnected_node(
    original: &Node,
    end: select::ConnectorEnd,
    target_item: Option<&Node>,
    pointer_world: [f64; 2],
    ctx: &Ctx,
) -> Node {
    let mut next = original.clone();
    match end {
        select::ConnectorEnd::Start => next.start_binding = target_item.map(|item| item.id.clone()),
        select::ConnectorEnd::End => next.end_binding = target_item.map(|item| item.id.clone()),
    }
    let gap = crate::markup::connector_gap(ctx.camera.zoom);
    let start_item = next
        .start_binding
        .as_deref()
        .and_then(|id| ctx.items.iter().copied().find(|i| i.id == id));
    let end_item = next
        .end_binding
        .as_deref()
        .and_then(|id| ctx.items.iter().copied().find(|i| i.id == id));
    let (a, b) = match (start_item, end_item) {
        (Some(from), Some(to)) => crate::markup::resolve_connector_endpoints(from, to, gap),
        (Some(from), None) => {
            let p1 = match end {
                select::ConnectorEnd::End => pointer_world,
                select::ConnectorEnd::Start => crate::markup::connector_endpoint_world(original, 1),
            };
            (crate::markup::connector_boundary_point(from, p1, gap), p1)
        }
        (None, Some(to)) => {
            let p0 = match end {
                select::ConnectorEnd::Start => pointer_world,
                select::ConnectorEnd::End => crate::markup::connector_endpoint_world(original, 0),
            };
            (p0, crate::markup::connector_boundary_point(to, p0, gap))
        }
        (None, None) => match end {
            select::ConnectorEnd::Start => (pointer_world, crate::markup::connector_endpoint_world(original, 1)),
            select::ConnectorEnd::End => (crate::markup::connector_endpoint_world(original, 0), pointer_world),
        },
    };
    crate::markup::set_connector_segment(&mut next, a, b);
    next
}

fn build_create_node(
    tool: Tool,
    points: &[[f64; 2]],
    precomputed_bounds: Option<[f64; 4]>,
    ctx: &Ctx,
    // Camera zoom when the gesture started: sizes the stroke the same in preview and commit.
    zoom: f64,
    preview: bool,
) -> Node {
    let start_world = points.first().copied().unwrap_or([0.0, 0.0]);
    let end_world = points.last().copied().unwrap_or(start_world);
    let is_shape_line = tool == Tool::Rectangle && ctx.shape_tool.is_line();
    let max_z = ctx.items.iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.0);

    if is_shape_line {
        let mut node = crate::tool::place(Tool::Draw, [0.0, 0.0], zoom, 0)
            .unwrap_or_else(|| panic!("tool template"));
        if preview {
            node.id = PREVIEW_CREATE_ID.into();
        }
        node.z = max_z + 1.0;
        let dist = screen_dist(ctx.camera.to_screen(start_world), ctx.camera.to_screen(end_world));
        if !preview && dist < 4.0 {
            let scale = crate::tool::spawn_scale(zoom);
            let width = 200.0 * scale;
            node.x = start_world[0] - width * 0.5;
            node.y = start_world[1];
            node.width = width;
            node.height = 1.0;
            node.points = vec![[0.0, 0.0], [width, 0.0]];
        } else {
            let min_x = start_world[0].min(end_world[0]);
            let min_y = start_world[1].min(end_world[1]);
            let max_x = start_world[0].max(end_world[0]);
            let max_y = start_world[1].max(end_world[1]);
            node.x = min_x;
            node.y = min_y;
            node.width = (max_x - min_x).max(1.0);
            node.height = (max_y - min_y).max(1.0);
            node.points = vec![
                [start_world[0] - min_x, start_world[1] - min_y],
                [end_world[0] - min_x, end_world[1] - min_y],
            ];
        }
        crate::tool::stamp_defaults(&mut node, tool, ctx.shape_tool, ctx.draw_mode, zoom, ctx.tool_defaults);
        crate::tool::apply_text_fill(&mut node, ctx.board_text_fill);
        return node;
    }

    let connector_points = [start_world, end_world];
    let (min_x, min_y, max_x, max_y, raw_points): (f64, f64, f64, f64, &[[f64; 2]]) =
        if tool == Tool::Connector {
            (
                start_world[0].min(end_world[0]),
                start_world[1].min(end_world[1]),
                start_world[0].max(end_world[0]),
                start_world[1].max(end_world[1]),
                &connector_points,
            )
        } else if let Some([min_x, min_y, max_x, max_y]) = precomputed_bounds {
            (min_x, min_y, max_x, max_y, points)
        } else {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for p in points {
                min_x = min_x.min(p[0]);
                min_y = min_y.min(p[1]);
                max_x = max_x.max(p[0]);
                max_y = max_y.max(p[1]);
            }
            (min_x, min_y, max_x, max_y, points)
        };
    let mut node = crate::tool::place(tool, [0.0, 0.0], zoom, 0)
        .unwrap_or_else(|| panic!("tool template"));
    if preview {
        node.id = PREVIEW_CREATE_ID.into();
    }
    node.z = max_z + 1.0;
    node.x = min_x;
    node.y = min_y;
    node.width = (max_x - min_x).max(1.0);
    node.height = (max_y - min_y).max(1.0);
    if matches!(tool, Tool::Draw | Tool::Connector) {
        node.points = raw_points.iter().map(|p| [p[0] - min_x, p[1] - min_y]).collect();
    }
    if tool == Tool::Draw {
        if node.points.len() == 1 {
            node.points.push(node.points[0]);
        }
        if !ctx.pen_color.is_empty() {
            node.stroke = ctx.pen_color.to_owned();
        }
        if ctx.draw_mode == DrawMode::Pen && ctx.pen_width.is_finite() && ctx.pen_width > 0.0 {
            node.stroke_width = (ctx.pen_width * crate::tool::spawn_scale(zoom)).clamp(0.5, 4096.0);
        }
    }
    if tool == Tool::Connector {
        node.start_binding = select::hit_at(ctx.items, start_world, ctx.camera.zoom)
            .map(|index| ctx.items[index].id.clone());
        node.end_binding = select::hit_at(ctx.items, end_world, ctx.camera.zoom)
            .map(|index| ctx.items[index].id.clone());
    }
    crate::tool::stamp_defaults(&mut node, tool, ctx.shape_tool, ctx.draw_mode, zoom, ctx.tool_defaults);
    crate::tool::apply_text_fill(&mut node, ctx.board_text_fill);
    node
}

pub(crate) enum HandleHit {
    Param(crate::markup::ParamHandleKind),
    Resize(select::Handle),
}

pub(crate) fn handle_hit_at(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: select::HandleMetrics,
    band: bool,
) -> Option<HandleHit> {
    let param = param_handle_at_dist(item, camera, screen, metrics);
    let resize = select::handle_at_with_dist(item, camera, screen, metrics, band);
    match (param, resize) {
        (Some((kind, pd)), Some((handle, rd))) => {
            if pd < rd {
                Some(HandleHit::Param(kind))
            } else {
                Some(HandleHit::Resize(handle))
            }
        }
        (Some((kind, _)), None) => Some(HandleHit::Param(kind)),
        (None, Some((handle, _))) => Some(HandleHit::Resize(handle)),
        (None, None) => None,
    }
}

fn param_handle_at_dist(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: select::HandleMetrics,
) -> Option<(crate::markup::ParamHandleKind, f64)> {
    if item.locked {
        return None;
    }
    let (kind, local) = crate::markup::shape_param_handle(item)?;
    let short_side = (item.width * camera.zoom).min(item.height * camera.zoom).max(0.0);
    let radius = if metrics.rotate_handle {
        metrics.hit_radius.min(short_side / 4.0)
    } else {
        metrics.hit_radius
    };
    let world = item_local_to_world(item, local);
    let pt = camera.to_screen(world);
    let dist = screen_dist(screen, pt);
    (dist <= radius).then_some((kind, dist))
}

fn item_local_to_world(item: &Node, local: [f64; 2]) -> [f64; 2] {
    if item.rotation == 0.0 {
        return [item.x + local[0], item.y + local[1]];
    }
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let dx = local[0] - item.width * 0.5;
    let dy = local[1] - item.height * 0.5;
    [
        item.x + item.width * 0.5 + dx * ca - dy * sa,
        item.y + item.height * 0.5 + dx * sa + dy * ca,
    ]
}

fn item_world_to_local(item: &Node, world: [f64; 2]) -> [f64; 2] {
    if item.rotation == 0.0 {
        return [world[0] - item.x, world[1] - item.y];
    }
    let (sa, ca) = (-item.rotation).to_radians().sin_cos();
    let dx = world[0] - item.x - item.width * 0.5;
    let dy = world[1] - item.y - item.height * 0.5;
    [
        dx * ca - dy * sa + item.width * 0.5,
        dx * sa + dy * ca + item.height * 0.5,
    ]
}

fn shifted(originals: &[Node], dx: f64, dy: f64) -> Vec<Node> {
    originals
        .iter()
        .map(|orig| {
            let mut next = orig.clone();
            next.x += dx;
            next.y += dy;
            if next.kind == Kind::Connector {
                next.start_binding = None;
                next.end_binding = None;
            }
            next
        })
        .collect()
}

/// What a marquee over `points` selects: the items it touches (the press-time selection too when Shift is held).
/// A marquee no larger than a touch slop selects nothing and keeps the pre-existing selection untouched.
/// Inside an entered group, a marquee picks only that group's items.
fn scope_ids(entered: Option<&str>, ctx: &Ctx, ids: Vec<String>) -> Vec<String> {
    let Some(entered) = entered else { return ids };
    ids.into_iter()
        .filter(|id| ctx.items.iter().any(|i| &i.id == id && inside_group(i, ctx, entered)))
        .collect()
}

fn marquee_ids(ctx: &Ctx, mode: SelectMode, points: &[[f64; 2]], base: &[String], shift: bool) -> Vec<String> {
    let rect = select::contour_bounds(points).expect("marquee has a start point");
    let mut ids = if shift { base.to_vec() } else { Vec::new() };
    if rect[2] * ctx.camera.zoom <= TOUCH_DRAG_PX && rect[3] * ctx.camera.zoom <= TOUCH_DRAG_PX {
        return ids;
    }
    let hits = match mode {
        SelectMode::Rect | SelectMode::SmartLasso => select::in_rect(ctx.items, rect),
        SelectMode::Ellipse => {
            let (center, radii) = ellipse_from_rect(rect);
            select::items_in_ellipse(ctx.items, center, radii)
        }
        SelectMode::Lasso => select::items_in_lasso(ctx.items, points),
    };
    for idx in hits {
        let item = ctx.items[idx];
        // A marquee that starts inside a frame picks what is inside, not the frame around it.
        if item.kind == Kind::Frame && select::point_in_item(item, points[0]) {
            continue;
        }
        let id = &item.id;
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.clone());
        }
    }
    ids
}
fn marquee_rect(a: [f64; 2], b: [f64; 2]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), (b[0] - a[0]).abs(), (b[1] - a[1]).abs()]
}

/// Click slop before a modifier drag starts: wider for touch, like a move.
fn drag_slop(ctx: &Ctx) -> f64 {
    if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX }
}

/// Whether a drag-to-create gesture travelled far enough on screen (zoom independent) to create.
fn create_dragged(ctx: &Ctx, start: [f64; 2], end: [f64; 2]) -> bool {
    crate::tool::is_create_drag(ctx.camera.to_screen(start), ctx.camera.to_screen(end))
}

fn screen_dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Frame and members an ungrouped multi-selection's handles scale: the resolved visible selected
/// items (`selected`) plus the hidden members of wholly selected groups (`unshown`). Locks are
/// computed from the full membership first (a locked group at any depth, and a locked bound connector,
/// still blocks scaling), then any visible or hidden connector bound to an endpoint outside the
/// moving set is left out so it follows its bindings instead of scaling. Returns `None` when fewer
/// than two visible items are selected or no visible member can scale.
pub(crate) fn multi_scale<'a>(
    selected: &[&'a Node],
    unshown: &[&'a Node],
    groups: &BTreeMap<String, Group>,
    entered: Option<&str>,
) -> Option<(Node, Vec<&'a Node>)> {
    if selected.len() < 2 {
        return None;
    }
    let locked = selected
        .iter()
        .chain(unshown.iter())
        .any(|item| item.locked || locked_scope(groups, item, entered).is_some());
    let moving_ids: std::collections::HashSet<&str> = selected
        .iter()
        .chain(unshown.iter())
        .map(|item| item.id.as_str())
        .collect();
    let follows = |item: &Node| {
        item.kind == Kind::Connector
            && [&item.start_binding, &item.end_binding]
                .into_iter()
                .flatten()
                .any(|id| !moving_ids.contains(id.as_str()))
    };
    let scaled_visible: Vec<&Node> = selected.iter().copied().filter(|item| !follows(item)).collect();
    if scaled_visible.is_empty() {
        return None;
    }
    let mut frame = transform::group_frame(scaled_visible.iter().copied());
    frame.locked = locked;
    let members = scaled_visible
        .into_iter()
        .chain(unshown.iter().copied().filter(|item| !follows(item)))
        .collect();
    Some((frame, members))
}

/// Double-click action of an unlocked item. A grouped image, GIF, video or frame drills in first
/// (`Select`); once it is the only selected item (`drilled_in`), the next double-click focuses it.
fn double_click_outcome(item: &Node, drilled_in: bool) -> Option<Outcome> {
    match item.kind {
        Kind::Text | Kind::Note | Kind::Table | Kind::Rectangle | Kind::Ellipse | Kind::Chip | Kind::Swatch => {
            Some(Outcome::BeginEdit(item.id.clone()))
        }
        Kind::Image | Kind::Gif | Kind::Video | Kind::Frame
            if item.group.is_some() && !drilled_in =>
        {
            Some(Outcome::Select(vec![item.id.clone()]))
        }
        Kind::Image | Kind::Gif | Kind::Video | Kind::Frame => {
            Some(Outcome::FocusToggle(item.id.clone()))
        }
        Kind::Embed => Some(Outcome::OpenPlayer(item.id.clone())),
        _ => None,
    }
}

/// The visible members to select when a Select-tool press at `world` lands on an exposed group fill.
pub(crate) fn fill_press_target(ctx: &Ctx, world: [f64; 2], hit: Option<&Node>) -> Option<Vec<String>> {
    if ctx.tool != Tool::Select || ctx.read_only || ctx.crop_mode || ctx.editing_text || ctx.group_fills.is_empty() {
        return None;
    }
    crate::group_fill::fill_target(ctx.group_fills, ctx.items, ctx.groups, world, hit)
}

/// The visible members of a group when a Select-tool press lands on its empty space (padding or a gap inside
/// its frame, no member and no fill): PureRef selects and moves the whole group from there.
fn frame_press_target(ctx: &Ctx, world: [f64; 2], hit: Option<&Node>) -> Option<(String, Vec<String>)> {
    if !ctx.canvas_first || hit.is_some() || ctx.tool != Tool::Select || ctx.read_only || ctx.crop_mode || ctx.editing_text {
        return None;
    }
    group_frame_hit(ctx, world, None, [0., 0.], 0.).map(|(group, ids, _)| (group, ids))
}

/// The lowest z of the items a press target resolves to: where the group's own background is drawn.
fn ids_min_z(ids: &[String], ctx: &Ctx) -> f64 {
    ids.iter()
        .filter_map(|id| ctx.items.iter().find(|i| &i.id == id).map(|i| i.z))
        .fold(f64::INFINITY, f64::min)
}

/// Whether `world` lies inside the frame of the group the selection exactly resolves to (a nested child
/// group included) *and* that frame outranks any exposed fill under the press: such a press keeps that
/// group, even when another group's fill covers the point.
pub(crate) fn in_selected_group_frame(
    groups: &BTreeMap<String, Group>,
    items: &[&Node],
    unshown: &[&Node],
    selection: &[String],
    fills: &[crate::group_fill::FillRect],
    world: [f64; 2],
    hit: Option<&Node>,
) -> bool {
    let Some((group, members)) = crate::doc::selected_group(groups, items, unshown, selection) else { return false };
    if !point_in_frame(&group_frame_rect(group, &members, fills), world, 0.) {
        return false;
    }
    let filled = crate::group_fill::exposed_fill_at(fills, world, hit.map(|item| item.z));
    let Some(fill) = filled else { return true };
    let min_z = members.iter().map(|item| item.z).fold(f64::INFINITY, f64::min);
    crate::group_fill::frame_outranks_fill(groups, group, min_z, fill)
}

fn selected_group_frame_holds(ctx: &Ctx, world: [f64; 2], hit: Option<&Node>) -> bool {
    in_selected_group_frame(ctx.groups, ctx.items, ctx.unshown_group_members, ctx.selection, ctx.group_fills, world, hit)
}

fn same_set(selection: &[String], ids: &[String]) -> bool {
    selection.len() == ids.len() && ids.iter().all(|id| selection.contains(id))
}

/// Border hit tolerance for a group's selection frame in screen pixels (matches `CONTAINER_EDGE_TOL`).
const GROUP_FRAME_EDGE_TOL: f64 = 8.0;

fn point_in_frame(frame: &Node, world: [f64; 2], tol: f64) -> bool {
    world[0] >= frame.x - tol
        && world[0] <= frame.x + frame.width + tol
        && world[1] >= frame.y - tol
        && world[1] <= frame.y + frame.height + tol
}

fn group_members_of<'a>(ctx: &Ctx<'a>, group: &str) -> Vec<&'a Node> {
    ctx.items
        .iter()
        .copied()
        .filter(|i| {
            !i.hidden
                && i.group
                    .as_deref()
                    .is_some_and(|g| crate::doc::in_group_subtree(ctx.groups, g, group))
        })
        .collect()
}

/// A group's transform frame: the background rect it draws when it has a fill, else its members' bounds.
/// Hit testing, handles, rotation and the selection outline all use this one rect.
pub(crate) fn group_frame_in(ctx: &Ctx, group: &str, members: &[&Node]) -> Node {
    group_frame_rect(group, members, ctx.group_fills)
}

/// [`group_frame_in`] over explicit fills, for callers outside the gesture context.
pub(crate) fn group_frame_rect(group: &str, members: &[&Node], fills: &[crate::group_fill::FillRect]) -> Node {
    let mut frame = transform::group_frame(members.iter().copied());
    if let Some(fill) = fills.iter().find(|f| f.group == group) {
        (frame.x, frame.y, frame.width, frame.height) = (fill.rect[0], fill.rect[1], fill.rect[2], fill.rect[3]);
    }
    frame
}

/// The direct child group of `parent` whose members' frame contains `world`, picking the topmost group
/// (highest max z, tie-break smallest frame area). A single-member group is not a group target: it is
/// selected as its member instead.
fn child_group_at<'a>(ctx: &Ctx<'a>, parent: &str, world: [f64; 2]) -> Option<(&'a str, Vec<&'a Node>)> {
    let mut best: Option<(&str, Vec<&Node>, f64, f64)> = None;
    for (gid, group) in ctx.groups {
        if group.parent.as_deref() != Some(parent) || gid.starts_with(crate::attach::PREFIX) {
            continue;
        }
        let members = group_members_of(ctx, gid);
        if members.len() < 2 {
            continue;
        }
        let frame = group_frame_in(ctx, gid, &members);
        if !point_in_frame(&frame, world, 0.0) {
            continue;
        }
        let top_z = members.iter().map(|i| i.z).fold(f64::NEG_INFINITY, f64::max);
        let area = (frame.width * frame.height).max(0.0);
        let replace = match &best {
            None => true,
            Some((_, _, bz, ba)) => top_z > *bz || (top_z == *bz && area < *ba),
        };
        if replace {
            best = Some((gid, members, top_z, area));
        }
    }
    best.map(|(gid, members, _, _)| (gid, members))
}

/// Resolve a group whose frame or empty interior contains `world` when no member item was hit.
/// Returns `(group_id, visible_member_ids, any_member_unlocked)`.
fn group_frame_hit(
    ctx: &Ctx,
    world: [f64; 2],
    last_click: Option<&(String, [f64; 2])>,
    screen: [f64; 2],
    slop: f64,
) -> Option<(String, Vec<String>, bool)> {
    let edge_tol = GROUP_FRAME_EDGE_TOL / ctx.camera.zoom.max(0.05);
    let build = |group: &str, members: &[&Node]| {
        let ids = members.iter().map(|i| i.id.clone()).collect();
        let any_unlocked = members.iter().any(|i| !i.locked);
        (group.to_owned(), ids, any_unlocked)
    };
    // 1. Currently selected group (frame interior or border edge). A press inside one of its child
    //    groups' frames drills one level deeper; its own empty space outside them keeps it selected.
    if let Some((group, members)) = crate::doc::selected_group(
        ctx.groups, ctx.items, ctx.unshown_group_members, ctx.selection,
    ) {
        let frame = group_frame_in(ctx, group, &members);
        if point_in_frame(&frame, world, edge_tol) {
            if let Some((child, child_members)) = child_group_at(ctx, group, world) {
                return Some(build(child, &child_members));
            }
            return Some(build(group, &members));
        }
    }
    // 2. Group whose frame/empty area received the first click of this double-click
    //    (click 1 deselected it so single-click-to-deselect keeps working).
    if let Some((group, start)) = last_click
        && screen_dist(screen, *start) <= slop
    {
        let members = group_members_of(ctx, group);
        if !members.is_empty() {
            let frame = group_frame_in(ctx, group, &members);
            if point_in_frame(&frame, world, edge_tol) {
                return Some(build(group, &members));
            }
        }
    }
    // 3. Any multi-item outermost group whose bounding box contains `world` (empty interior),
    //    picking the topmost group (highest max z, tie-break smallest frame area).
    let mut by_root: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
    for &item in ctx.items {
        if !item.hidden
            && let Some(g) = item.group.as_deref()
        {
            let root = crate::doc::outermost_group_id(ctx.groups, g);
            by_root.entry(root).or_default().push(item);
        }
    }
    let mut best: Option<(&str, Vec<&Node>, f64, f64)> = None;
    for (root, members) in by_root {
        if members.len() < 2 {
            continue;
        }
        let frame = group_frame_in(ctx, root, &members);
        if !point_in_frame(&frame, world, 0.0) {
            continue;
        }
        let top_z = members.iter().map(|i| i.z).fold(f64::NEG_INFINITY, f64::max);
        let area = (frame.width * frame.height).max(0.0);
        let replace = match &best {
            None => true,
            Some((_, _, bz, ba)) => top_z > *bz || (top_z == *bz && area < *ba),
        };
        if replace {
            best = Some((root, members, top_z, area));
        }
    }
    best.map(|(root, members, _, _)| build(root, &members))
}

/// A press, tap or shift-click on an unlocked group member acts on that member alone under `canvas_first`
/// (PureRef); the whole group is selected from its empty space instead. An image's attached ink group, an
/// explicitly locked group at any nesting depth (until entered by double-click), and the web viewer
/// (`!canvas_first`) stay one unit.
/// Windows desktop (Figma-style): a click on a group member selects the whole group at the current scope and a
/// double-click drills one level deeper. Mac (PureRef) and the web keep their own rules.
fn group_first(ctx: &Ctx) -> bool {
    ctx.canvas_first && ctx.platform == crate::Platform::Windows
}

fn group_ids_for(item: &Node, ctx: &Ctx, entered: Option<&str>) -> Vec<String> {
    let Some(g) = item.group.as_deref() else { return vec![item.id.clone()] };
    // A locked group is one unit however deep it sits: pressing a member keeps the whole group selected.
    if let Some(locked) = locked_scope_group(item, ctx, entered) {
        let mut members = group_subtree_ids(ctx, locked);
        if !members.contains(&item.id) {
            members.push(item.id.clone());
        }
        return members;
    }
    if let Some(entered) = entered.filter(|e| inside_group(item, ctx, e)) {
        return entered_ids(item, ctx, entered);
    }
    let root = crate::doc::outermost_group_id(ctx.groups, g);
    let whole_group = !ctx.canvas_first || group_first(ctx) || root.starts_with(crate::attach::PREFIX);
    if !whole_group {
        return vec![item.id.clone()];
    }
    let mut members = group_subtree_ids(ctx, root);
    if !members.contains(&item.id) {
        members.push(item.id.clone());
    }
    members
}

fn select_for_press(item: &Node, shift: bool, ctx: &Ctx, entered: Option<&str>) -> (Vec<String>, Vec<Outcome>) {
    let mut outcomes = Vec::new();
    let group_ids = group_ids_for(item, ctx, entered);
    let next_selection = if shift {
        let mut next = ctx.selection.to_vec();
        if next.iter().any(|id| id == &item.id) {
            next.retain(|id| !group_ids.contains(id));
        } else {
            for id in group_ids {
                if !next.contains(&id) {
                    next.push(id);
                }
            }
        }
        outcomes.push(Outcome::Select(next.clone()));
        next
    } else if !ctx.selection.iter().any(|id| id == &item.id) {
        outcomes.push(Outcome::Select(group_ids.clone()));
        group_ids
    } else {
        ctx.selection.to_vec()
    };
    (next_selection, outcomes)
}

/// The unlocked items a move drag carries: a member of a locked group never moves (the group is one
/// unit, selected from its frame or its hierarchy row instead).
/// Whether `world` lies inside the union box of the selected visible items.
fn inside_selection_box(ctx: &Ctx, world: [f64; 2]) -> bool {
    let mut b: Option<[f64; 4]> = None;
    for item in ctx.items.iter().filter(|i| !i.hidden && ctx.selection.iter().any(|id| id == &i.id)) {
        let [x, y, w, h] = crate::arrange::bounds(item);
        b = Some(match b {
            None => [x, y, x + w, y + h],
            Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x + w), y1.max(y + h)],
        });
    }
    b.is_some_and(|[x0, y0, x1, y1]| world[0] >= x0 && world[0] <= x1 && world[1] >= y0 && world[1] <= y1)
}

/// Topmost unlocked frame whose box holds `world` (the smaller one when frames nest).
fn frame_interior_at(items: &[&Node], world: [f64; 2]) -> Option<String> {
    items.iter()
        .filter(|i| i.kind == Kind::Frame && !i.hidden && !i.locked && select::point_in_item(i, world))
        .min_by(|a, b| (a.width * a.height).total_cmp(&(b.width * b.height)))
        .map(|i| i.id.clone())
}

fn unlocked_originals(selection: &[String], ctx: &Ctx, entered: Option<&str>) -> Vec<Node> {
    ctx.items
        .iter()
        .copied()
        .filter(|i| {
            !i.locked
                && selection.iter().any(|id| id == &i.id)
                && !(i.kind == Kind::Connector && (i.start_binding.is_some() || i.end_binding.is_some()))
                && locked_scope_group(i, ctx, entered).is_none()
        })
        .cloned()
        .collect()
}

/// Select the group's members (when any is unlocked and they are not already selected) and focus it.
fn group_focus_outcomes(ctx: &Ctx, root: String, members: Option<Vec<String>>) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    if let Some(members) = members
        && !same_ids(ctx.selection, &members)
    {
        outcomes.push(Outcome::Select(members));
    }
    outcomes.push(Outcome::FocusGroup(root));
    outcomes
}

fn same_ids(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

fn resolve_tap(target: TapTarget, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
    match target {
        TapTarget::Empty => {
            if !p.shift && !ctx.selection.is_empty() {
                vec![Outcome::Select(Vec::new())]
            } else {
                Vec::new()
            }
        }
        TapTarget::Item { id, group_ids } => {
            if p.shift {
                let mut next = ctx.selection.to_vec();
                if next.iter().any(|existing| existing == &id) {
                    next.retain(|existing| !group_ids.contains(existing));
                } else {
                    for gid in group_ids {
                        if !next.contains(&gid) {
                            next.push(gid);
                        }
                    }
                }
                vec![Outcome::Select(next)]
            } else {
                vec![Outcome::Select(group_ids)]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::place;

    fn node(tool: Tool, id: &str, x: f64, y: f64, locked: bool) -> Node {
        let mut n = place(tool, [x + 120., y + 80.], 1., 0).unwrap();
        n.id = id.into();
        n.x = x;
        n.y = y;
        n.width = 240.;
        n.height = 160.;
        n.locked = locked;
        n
    }

    fn pointer(at: [f64; 2]) -> Pointer {
        Pointer {
            at,
            button: Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false, held: None,
            pressure: None,
        }
    }

    fn ctx<'a>(items: &'a [&'a Node], selection: &'a [String], tool: Tool) -> Ctx<'a> {
        static EMPTY: std::sync::OnceLock<BTreeMap<String, Group>> = std::sync::OnceLock::new();
        static EMPTY_DEFAULTS: std::sync::OnceLock<BTreeMap<String, crate::tool::ToolStyleDefaults>> =
            std::sync::OnceLock::new();
        Ctx {
            items,
            unshown_group_members: &[],
            erase_pinned: HashSet::new(),
            groups: EMPTY.get_or_init(BTreeMap::new),
            group_fills: &[],
            selection,
            camera: Camera::default(),
            tool,
            shape_tool: crate::tool::ShapeTool::default(),
            tool_defaults: EMPTY_DEFAULTS.get_or_init(BTreeMap::new),
            board_text_fill: None,
            canvas_first: false,
            canvas_locked: false,
            crop_mode: false,
            crop_shape: CropShape::Rect,
            draw_mode: DrawMode::Pen,
            draw_session: false,
            select_mode: SelectMode::Rect,
            editing_text: false,
            pen_color: crate::theme::ACCENT_DEFAULT_HEX,
            pen_width: 3.0,
            nav: Default::default(),
            read_only: false,
            drag_copy: false,
            coarse: false,
            mouse: {
                static NONE: std::sync::OnceLock<crate::nav::MouseBindings> = std::sync::OnceLock::new();
                NONE.get_or_init(Default::default)
            },
            platform: crate::Platform::Mac,
            handle_scale: 1.0,
        }
    }

    #[test]
    fn press_on_empty_space_inside_multi_selection_box_moves_the_selection() {
        let a = node(Tool::Rectangle, "a", 0., 0., false);
        let b = node(Tool::Rectangle, "b", 400., 0., false);
        let items = [&a, &b];
        let selection = ["a".to_string(), "b".to_string()];
        let ctx = ctx(&items, &selection, Tool::Select);

        let mut gesture = Gesture::default();
        assert!(gesture.down(&pointer([320., 80.]), &ctx).is_empty());
        assert!(matches!(gesture.state, State::Move { ref originals, .. } if originals.len() == 2));
        let moved = gesture.moved(&pointer([360., 120.]), &ctx);
        assert!(!moved.iter().any(|o| matches!(o, Outcome::Marquee(_) | Outcome::Select(_))), "{moved:?}");
        gesture.up(&pointer([360., 120.]), &ctx);

        let mut gesture = Gesture::default();
        assert_eq!(gesture.down(&pointer([700., 80.]), &ctx), [Outcome::Select(Vec::new())]);
    }

    #[test]
    fn coarse_shaped_selection_pans_empty_canvas_until_held() {
        for mode in [SelectMode::Ellipse, SelectMode::Lasso] {
            let ctx = Ctx { coarse: true, select_mode: mode, ..ctx(&[], &[], Tool::Select) };
            let mut gesture = Gesture::default();
            let start = pointer([20., 20.]);
            assert!(gesture.down(&start, &ctx).is_empty());
            assert!(matches!(gesture.moved(&pointer([40., 20.]), &ctx).as_slice(), [Outcome::Camera(_)]));
            gesture.up(&pointer([40., 20.]), &ctx);

            assert!(gesture.down(&start, &ctx).is_empty());
            assert!(gesture.hold(&start, &ctx).is_empty());
            assert_eq!(gesture.up(&start, &ctx), [Outcome::ContextMenu(start.at)]);

            gesture.down(&start, &ctx);
            gesture.hold(&start, &ctx);
            let end = pointer([40., 45.]);
            assert!(matches!(gesture.moved(&end, &ctx).as_slice(), [Outcome::ShapedMarquee(Some(_))]));
        }
    }

    #[test]
    fn rotate_zone_rotates_and_blocked_when_editing_or_cropping() {
        let mut image = node(Tool::Rectangle, "img", 100., 100., false);
        image.kind = Kind::Image;
        let items = [&image];
        let selected = ["img".into()];
        let c = ctx(&items, &selected, Tool::Select);
        let mut g = Gesture::default();

        // Dragging the right rotate zone rotates around the item's center with Shift snapping to 15°.
        let start = [354., 180.]; // right midpoint [340, 180] + 14 px outward
        let mut down_p = pointer(start);
        down_p.shift = true;
        assert!(g.down(&down_p, &c).is_empty());
        assert!(g.is_rotating());
        let mut move_p = pointer([220., 314.]); // 90° clockwise around center [220, 180]
        move_p.shift = true;
        let preview = g.moved(&move_p, &c);
        let [Outcome::Preview(nodes)] = preview.as_slice() else { panic!("expected rotate preview") };
        assert!((nodes[0].rotation - 90.).abs() < 1e-9);
        let committed = g.up(&move_p, &c);
        let [Outcome::Commit(nodes)] = committed.as_slice() else { panic!("expected rotate commit") };
        assert!((nodes[0].rotation - 90.).abs() < 1e-9);

        // Dragging the edge midpoint itself resizes instead of rotating.
        assert!(g.down(&pointer([340., 180.]), &c).is_empty());
        assert!(g.is_resizing_item());
        g.cancel();

        // Cropping and text editing disable rotate zones.
        let mut cropping = ctx(&items, &selected, Tool::Select);
        cropping.crop_mode = true;
        g.down(&pointer(start), &cropping);
        assert!(!g.is_rotating());
        g.cancel();

        let mut editing = ctx(&items, &selected, Tool::Select);
        editing.editing_text = true;
        g.down(&pointer(start), &editing);
        assert!(!g.is_rotating());
    }

    #[test]
    fn primary_modifier_body_drag_rotates_free_and_snaps_with_shift() {
        let mut image = node(Tool::Rectangle, "img", 100., 100., false);
        image.kind = Kind::Image;
        let items = [&image];
        let selected: [String; 0] = [];
        let c = ctx(&items, &selected, Tool::Select);
        for (shift, expect) in [(false, 100.), (true, 105.)] {
            let mut g = Gesture::default();
            let mut down = pointer([320., 180.]); // body, right of centre [220, 180]
            down.cmd = true;
            down.shift = shift;
            g.down(&down, &c);
            assert!(g.is_rotating());
            let a = 100f64.to_radians();
            let mut mv = pointer([220. + 100. * a.cos(), 180. + 100. * a.sin()]);
            mv.cmd = true;
            mv.shift = shift;
            g.moved(&mv, &c);
            let committed = g.up(&mv, &c);
            let [Outcome::Commit(nodes)] = committed.as_slice() else { panic!("expected rotate commit") };
            assert!((nodes[0].rotation - expect).abs() < 1e-6, "{shift}: {}", nodes[0].rotation);
        }
    }

    #[test]
    fn primary_drag_on_group_member_or_empty_interior_rotates_whole_group() {
        // Two grouped images side by side with a gap: frame [100, 100]–[500, 200], centre [300, 150].
        let mut a = node(Tool::Rectangle, "a", 100., 100., false);
        let mut b = node(Tool::Rectangle, "b", 400., 100., false);
        for (n, x) in [(&mut a, 100.), (&mut b, 400.)] {
            (n.kind, n.x, n.width, n.height, n.group) = (Kind::Image, x, 100., 100., Some("g".into()));
        }
        let items = [&a, &b];
        let none: [String; 0] = [];
        let both = ["a".to_string(), "b".to_string()];
        // Press on a member of the selected group, on the gap between members, and on the gap of the selected group.
        for (press, selection, shift, expect) in [
            ([150., 150.], &both[..], false, 90.),
            ([300., 120.], &none[..], false, 90.),
            ([300., 120.], &both[..], true, 90.),
        ] {
            let c = ctx(&items, selection, Tool::Select);
            let mut g = Gesture::default();
            let mut down = pointer(press);
            (down.cmd, down.shift) = (true, shift);
            let out = g.down(&down, &c);
            assert!(g.is_rotating(), "{press:?}");
            if selection.is_empty() {
                assert_eq!(out, vec![Outcome::Select(both.to_vec())], "{press:?}");
            }
            // Turn the press point by +88° around the group centre; Shift snaps to 90°.
            let (r, a0) = ((press[0] - 300f64).hypot(press[1] - 150.), (press[1] - 150f64).atan2(press[0] - 300.));
            let t = a0 + if shift { 88f64 } else { 90f64 }.to_radians();
            let mut mv = pointer([300. + r * t.cos(), 150. + r * t.sin()]);
            (mv.cmd, mv.shift) = (true, shift);
            g.moved(&mv, &c);
            let up = g.up(&mv, &c);
            let [Outcome::Commit(nodes)] = up.as_slice() else { panic!("expected group rotate commit") };
            assert_eq!(nodes.len(), 2);
            for n in nodes {
                let off = (n.rotation - expect).rem_euclid(360.);
                assert!(off.min(360. - off) < 1e-6, "{press:?} {}: {}", n.id, n.rotation);
            }
        }
    }

    #[test]
    fn primary_body_rotate_skips_handles_connectors_and_tremor() {
        let mut image = node(Tool::Rectangle, "img", 100., 100., false);
        image.kind = Kind::Image;
        let selected = ["img".to_string()];
        let items = [&image];
        let c = ctx(&items, &selected, Tool::Select);
        // ⌘ on the selected image's corner handle resizes (snap disabled upstream) rather than rotating.
        let mut down = pointer([image.x + image.width - 2., image.y + image.height - 2.]);
        down.cmd = true;
        let mut g = Gesture::default();
        g.down(&down, &c);
        assert!(!g.is_rotating(), "handle press must not rotate");
        // Tremor within the slop neither previews nor commits.
        let unsel: [String; 0] = [];
        let c = ctx(&items, &unsel, Tool::Select);
        let mut down = pointer([320., 180.]);
        down.cmd = true;
        let mut g = Gesture::default();
        g.down(&down, &c);
        assert!(g.is_rotating());
        let mut mv = pointer([320., 181.]);
        mv.cmd = true;
        assert!(g.moved(&mv, &c).is_empty());
        assert!(g.up(&mv, &c).is_empty());
        // Unbound connectors never rotate.
        let mut line = node(Tool::Rectangle, "ln", 100., 100., false);
        line.kind = Kind::Connector;
        let items = [&line];
        let c = ctx(&items, &unsel, Tool::Select);
        let mut g = Gesture::default();
        let mut down = pointer([line.x + 50., line.y + 50.]);
        down.cmd = true;
        g.down(&down, &c);
        assert!(!g.is_rotating());
    }

    #[test]
    fn locked_group_never_transforms_on_canvas() {
        let mut a = node(Tool::Rectangle, "a", 100., 100., false);
        let mut b = node(Tool::Rectangle, "b", 400., 100., false);
        (a.group, b.group) = (Some("g".into()), Some("g".into()));
        let items = [&a, &b];
        let sel = ["a".to_string(), "b".to_string()];
        for locked in [true, false] {
            let groups = BTreeMap::from([("g".to_string(), Group { locked, ..Default::default() })]);
            let c = Ctx { groups: &groups, ..ctx(&items, &sel, Tool::Select) };
            // Bottom-right corner handle of the group frame.
            let mut g = Gesture::default();
            g.down(&pointer([640. - 1., 260. - 1.]), &c);
            assert_eq!(matches!(g.state, State::Resize { .. }), !locked, "handle, locked={locked}");
            // ⌘-drag body rotate and ⌥⌘ scale on a member.
            let mut g = Gesture::default();
            g.down(&Pointer { cmd: true, ..pointer([200., 180.]) }, &c);
            assert_eq!(g.is_rotating(), !locked, "rotate, locked={locked}");
            let mut g = Gesture::default();
            g.down(&Pointer { cmd: true, alt: true, ..pointer([200., 180.]) }, &c);
            assert_eq!(matches!(g.state, State::ModDrag { .. }), !locked, "scale, locked={locked}");
            // Inside the entered group the member is scoped on its own and transforms.
            let mut g = Gesture { entered_group: Some("g".into()), ..Gesture::default() };
            g.down(&Pointer { cmd: true, ..pointer([200., 180.]) }, &c);
            assert!(g.is_rotating(), "entered, locked={locked}");
        }
    }

    #[test]
    fn empty_space_click_drills_into_nested_groups_one_level_at_a_time() {
        // A ⊃ B ⊃ C: each level's own empty space lies outside its child's frame, so every click goes one deeper.
        let mut groups = BTreeMap::new();
        groups.insert("A".to_string(), Group::default());
        groups.insert("B".to_string(), Group { parent: Some("A".into()), ..Default::default() });
        groups.insert("C".to_string(), Group { parent: Some("B".into()), ..Default::default() });
        let make = |id: &str, group: &str, x: f64, y: f64, w: f64, h: f64| {
            let mut n = node(Tool::Rectangle, id, x, y, false);
            (n.width, n.height, n.group) = (w, h, Some(group.into()));
            n
        };
        let (a, b1, b2, c1, c2) = (
            make("a", "A", 0., 0., 60., 60.),
            make("b1", "B", 200., 0., 60., 60.),
            make("b2", "B", 300., 0., 60., 60.),
            make("c1", "C", 210., 100., 30., 30.),
            make("c2", "C", 210., 150., 30., 30.),
        );
        let items = [&a, &b1, &b2, &c1, &c2];
        let ids = |list: &[&str]| list.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let sorted = |mut v: Vec<String>| {
            v.sort();
            v
        };
        let selected = |out: &[Outcome]| {
            let ids = out
                .iter()
                .find_map(|o| match o {
                    Outcome::Select(ids) => Some(ids.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("expected a group selection: {out:?}"));
            sorted(ids)
        };
        let all = ids(&["a", "b1", "b2", "c1", "c2"]);
        let b_only = ids(&["b1", "b2", "c1", "c2"]);
        let c_only = ids(&["c1", "c2"]);

        // Nothing selected: the outer group's own empty space selects it.
        let none: Vec<String> = Vec::new();
        let c = Ctx { groups: &groups, canvas_first: true, ..ctx(&items, &none, Tool::Select) };
        let mut g = Gesture::default();
        assert_eq!(selected(&g.down(&pointer([100., 150.]), &c)), sorted(all.clone()));

        // Outer group selected: a click on B's empty space (between its members) selects B alone.
        let c = Ctx { groups: &groups, canvas_first: true, ..ctx(&items, &all, Tool::Select) };
        let mut g = Gesture::default();
        assert_eq!(selected(&g.down(&pointer([270., 30.]), &c)), sorted(b_only.clone()));

        // B selected: a click inside C's frame selects C, one level deeper again.
        let c = Ctx { groups: &groups, canvas_first: true, ..ctx(&items, &b_only, Tool::Select) };
        let mut g = Gesture::default();
        assert_eq!(selected(&g.down(&pointer([230., 140.]), &c)), sorted(c_only.clone()));

        // C's own empty space (outside any child frame) keeps C selected without flicker.
        let c = Ctx { groups: &groups, canvas_first: true, ..ctx(&items, &c_only, Tool::Select) };
        let mut g = Gesture::default();
        let out = g.down(&pointer([230., 140.]), &c);
        assert!(!out.iter().any(|o| matches!(o, Outcome::Select(_))), "no flicker: {out:?}");
        assert!(matches!(g.state, State::Move { .. }), "the selected group starts a move");
    }

    #[test]
    fn frame_interior_click_selects_the_frame_but_a_drag_marquees() {
        let mut frame = node(Tool::Frame, "fr", 100., 100., false);
        frame.kind = Kind::Frame;
        let items = [&frame];
        let none: Vec<String> = Vec::new();
        let c = ctx(&items, &none, Tool::Select);
        let inside = [220., 180.];
        // A click on the empty interior selects the frame.
        let mut g = Gesture::default();
        g.down(&pointer(inside), &c);
        let out = g.up(&pointer(inside), &c);
        assert!(out.iter().any(|o| matches!(o, Outcome::Select(ids) if ids == &["fr".to_string()])), "{out:?}");
        // A drag from the same spot is a marquee and never selects the frame by itself.
        let mut g = Gesture::default();
        g.down(&pointer(inside), &c);
        g.moved(&pointer([260., 220.]), &c);
        let out = g.up(&pointer([260., 220.]), &c);
        assert!(!out.iter().any(|o| matches!(o, Outcome::Select(ids) if ids == &["fr".to_string()])), "{out:?}");
    }

    #[test]
    fn rebound_mouse_controls_drive_the_canvas() {
        use crate::nav::MouseBindings;
        let mut image = node(Tool::Rectangle, "img", 100., 100., false);
        image.kind = Kind::Image;
        let items = [&image];
        let selected = ["img".to_string()];
        let on = [320., 180.];
        let press = |button, f: fn(&mut Pointer)| {
            let mut p = Pointer { button, ..pointer(on) };
            f(&mut p);
            p
        };
        let with = |json: &str| Box::leak(Box::new(MouseBindings::from_json(json))) as &MouseBindings;
        let mut c = ctx(&items, &selected, Tool::Select);
        // Mouse 5 is its own button and pans by default like Mouse 4.
        let mut g = Gesture::default();
        g.down(&press(Button::Aux2, |_| {}), &c);
        assert!(matches!(g.state, State::Pan { .. }));
        // Rotate on RMB (on Windows `mod` is Ctrl); the old ⌘-drag chord is released.
        c.mouse = with(r#"{"rotate":["mod+rmb"]}"#);
        c.platform = crate::Platform::Windows;
        let mut g = Gesture::default();
        g.down(&press(Button::Right, |p| p.ctrl = true), &c);
        assert!(g.is_rotating(), "re-bound rotate");
        c.platform = crate::Platform::Mac;
        let mut g = Gesture::default();
        g.down(&press(Button::Right, |p| p.ctrl = true), &c);
        assert!(!g.is_rotating(), "mod is ⌘ on macOS");
        let mut g = Gesture::default();
        g.down(&press(Button::Left, |p| p.cmd = true), &c);
        assert!(!g.is_rotating(), "⌘-drag no longer rotates");
        // Scale on Mouse 4; ⌥⌘-drag no longer scales.
        c.mouse = with(r#"{"scale":["mouse4"]}"#);
        let mut g = Gesture::default();
        g.down(&press(Button::Aux, |_| {}), &c);
        assert!(matches!(g.state, State::ModDrag { kind: ModDragKind::Scale, .. }));
        let mut g = Gesture::default();
        g.down(&press(Button::Left, |p| { p.alt = true; p.cmd = true }), &c);
        assert!(!matches!(g.state, State::ModDrag { .. }));
        // Continuous deselect on Mouse 4 removes the item under the pointer; Mouse 5 keeps panning.
        c.mouse = with(r#"{"continuous-deselect":["mouse4"],"pan":["mmb","alt+lmb","mouse5"]}"#);
        let mut g = Gesture::default();
        assert_eq!(g.down(&press(Button::Aux, |_| {}), &c), vec![Outcome::Select(Vec::new())]);
        g.up(&press(Button::Aux, |_| {}), &c);
        let mut g = Gesture::default();
        g.down(&press(Button::Aux2, |_| {}), &c);
        assert!(matches!(g.state, State::Pan { .. }));
        // A held letter owns a plain left press over a camera re-bound to LMB.
        c.mouse = with(r#"{"pan":["lmb"]}"#);
        let mut g = Gesture::default();
        g.down(&press(Button::Left, |_| {}), &c);
        assert!(matches!(g.state, State::Pan { .. }));
        let mut g = Gesture::default();
        g.down(&press(Button::Left, |p| p.held = Some('d')), &c);
        assert!(!matches!(g.state, State::Pan { .. }), "held D shows image info");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn ctrl_click_never_rotates_on_macos() {
        let mut image = node(Tool::Rectangle, "img", 100., 100., false);
        image.kind = Kind::Image;
        let items = [&image];
        let unsel: [String; 0] = [];
        let c = ctx(&items, &unsel, Tool::Select);
        let mut down = pointer([320., 180.]);
        down.ctrl = true;
        let mut g = Gesture::default();
        g.down(&down, &c);
        assert!(!g.is_rotating());
    }

    #[test]
    fn crop_corner_commit_matches_preview() {
        let mut image = node(Tool::Rectangle, "image", 100., 100., false);
        image.kind = Kind::Image;
        image.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let items = [&image]; let selected = ["image".into()];
        let mut context = ctx(&items, &selected, Tool::Select); context.crop_mode = true;
        let mut gesture = Gesture::default();
        gesture.down(&pointer([100., 100.]), &context);
        let preview = gesture.moved(&pointer([112., 108.]), &context);
        let committed = gesture.up(&pointer([112., 108.]), &context);
        let [Outcome::Preview(nodes)] = preview.as_slice() else { panic!("crop preview"); };
        let [Outcome::Commit(final_nodes)] = committed.as_slice() else { panic!("crop commit"); };
        assert_eq!(nodes, final_nodes);
        for (actual, expected) in nodes[0].crop.unwrap().iter().zip([0.275, 0.275, 0.475, 0.475]) {
            assert!((*actual - expected).abs() < 1e-9);
        }
        assert!((nodes[0].x - 112.).abs() < 1e-9 && (nodes[0].y - 108.).abs() < 1e-9);
    }

    #[test]
    fn shift_locks_crop_aspect_and_shift_alt_makes_it_square() {
        let mut image = node(Tool::Rectangle, "image", 100., 100., false);
        image.kind = Kind::Image;
        image.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let items = [&image]; let selected = ["image".into()];
        let mut context = ctx(&items, &selected, Tool::Select); context.crop_mode = true;
        for (alt, ratio) in [(false, 1.5), (true, 1.)] {
            let mut gesture = Gesture::default();
            gesture.down(&pointer([100., 100.]), &context); // top-left crop corner
            let mut mv = pointer([112., 140.]);
            (mv.shift, mv.alt) = (true, alt);
            let preview = gesture.moved(&mv, &context);
            let committed = gesture.up(&mv, &context);
            let [Outcome::Preview(nodes)] = preview.as_slice() else { panic!("crop preview") };
            let [Outcome::Commit(final_nodes)] = committed.as_slice() else { panic!("crop commit") };
            assert_eq!(nodes, final_nodes);
            let n = &nodes[0];
            assert!((n.width / n.height - ratio).abs() < 1e-9, "alt={alt}: {}x{}", n.width, n.height);
            // The opposite (bottom-right) corner stays put.
            let c = n.crop.unwrap();
            assert!((c[0] + c[2] - 0.75).abs() < 1e-9 && (c[1] + c[3] - 0.75).abs() < 1e-9, "{c:?}");
        }
        // A crop flush with the source's top-left: the clamped top-left handle still anchors bottom-right.
        image.crop = Some([0., 0., 0.5, 0.5]);
        let shift = Pointer { shift: true, ..pointer([0., 0.]) };
        for delta in [[0., 20.], [-10., 20.]] {
            let c = crop_drag_locked(&image, 4, delta, &shift).crop.unwrap();
            assert!((c[0] + c[2] - 0.5).abs() < 1e-9 && (c[1] + c[3] - 0.5).abs() < 1e-9, "{delta:?}: {c:?}");
        }
    }

    #[test]
    fn shift_alt_rotates_each_selected_item_about_its_own_centre() {
        let a = node(Tool::Rectangle, "a", 100., 100., false);
        let b = node(Tool::Rectangle, "b", 500., 100., false);
        let items = [&a, &b];
        let selected = ["a".to_owned(), "b".to_owned()];
        let c = ctx(&items, &selected, Tool::Select);
        let mut g = Gesture::default();
        let mut down = pointer([320., 180.]);
        down.cmd = true;
        g.down(&down, &c);
        assert!(g.is_rotating());
        let mut mv = pointer([420., 80.]);
        (mv.cmd, mv.shift, mv.alt) = (true, true, true);
        g.moved(&mv, &c);
        let committed = g.up(&mv, &c);
        let [Outcome::Commit(nodes)] = committed.as_slice() else { panic!("expected rotate commit") };
        for (orig, next) in [&a, &b].into_iter().zip(nodes) {
            assert_eq!(transform::center(next), transform::center(orig), "{}", orig.id);
            assert!(next.rotation != 0. && next.rotation == nodes[0].rotation, "{}", next.rotation);
        }
    }

    #[test]
    fn shift_snaps_line_shapes_to_45_degrees_and_box_shapes_to_one_to_one() {
        let mut c_line = ctx(&[], &[], Tool::Rectangle);
        c_line.shape_tool = crate::tool::ShapeTool::Line;
        let mut c_rect = ctx(&[], &[], Tool::Ellipse);
        c_rect.shape_tool = crate::tool::ShapeTool::Ellipse;
        c_rect.draw_session = true;
        for (c, expect) in [(&c_line, None), (&c_rect, Some((80., 80.)))] {
            let mut g = Gesture::default();
            g.down(&pointer([100., 100.]), c);
            assert!(matches!(g.state, State::Create { .. }), "{expect:?}");
            let mv = Pointer { shift: true, ..pointer([180., 170.]) };
            g.moved(&mv, c);
            let up = g.up(&mv, c);
            let [Outcome::Commit(nodes)] = up.as_slice() else { panic!("commit {expect:?}: {}", up.len()) };
            match expect {
                Some(size) => assert_eq!((nodes[0].width, nodes[0].height), size),
                None => {
                    let [a, b] = [nodes[0].points[0], nodes[0].points[1]];
                    assert!(((b[0] - a[0]).abs() - (b[1] - a[1]).abs()).abs() < 1e-9, "45°: {:?}", nodes[0].points);
                }
            }
        }
    }

    #[test]
    fn held_s_and_d_readouts_show_rgb_hsv_hex_and_image_info() {
        assert_eq!(color_hud_text([0xAA, 0x22, 0x11]), "#AA2211  RGB 170, 34, 17  HSV 7°, 90%, 67%");
        assert_eq!(color_hud_text([0, 0, 0]), "#000000  RGB 0, 0, 0  HSV 0°, 0%, 0%");
        let mut image = node(Tool::Rectangle, "img", 0., 0., false);
        image.kind = Kind::Image;
        image.name = "cat.png".into();
        image.crop = Some([0., 0., 0.5, 1.]);
        image.rotation = 90.;
        image.flip_x = true;
        let text = image_info_text(&image, Some((960., 320.)), Some([12, 34]));
        assert_eq!(text, "cat.png\n960 × 320 px\nCrop 480 × 320 px\nScale 50 %\nSize 240 × 160\nRotation 90.0°\nFlipped H\nPixel 12, 34");
    }

    fn group_click_fixture() -> (Vec<Node>, BTreeMap<String, Group>) {
        let mk = |id: &str, x: f64, grp: &str| {
            let mut n = node(Tool::Rectangle, id, x, 0., false);
            n.kind = Kind::Image;
            n.group = Some(grp.into());
            n
        };
        let items = vec![mk("img1", 0., "B"), mk("img2", 300., "B"), mk("img3", 600., "A")];
        let groups: BTreeMap<String, Group> = [
            ("A".to_owned(), Group { name: "A".into(), ..Default::default() }),
            ("B".to_owned(), Group { name: "B".into(), parent: Some("A".into()), ..Default::default() }),
        ]
        .into();
        (items, groups)
    }

    fn sorted_ids(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    fn select_of(out: &[Outcome]) -> Option<Vec<String>> {
        out.iter().find_map(|o| if let Outcome::Select(ids) = o { Some(sorted_ids(ids.clone())) } else { None })
    }

    #[test]
    fn windows_click_selects_the_group_and_double_click_drills_one_level_at_a_time() {
        let (items, groups) = group_click_fixture();
        let refs: Vec<&Node> = items.iter().collect();
        let ids = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let mk_ctx = |sel: &'static [String]| {
            let mut c = ctx(&refs, sel, Tool::Select);
            c.groups = &groups;
            c.canvas_first = true;
            c.platform = crate::Platform::Windows;
            c
        };
        let leak = |v: Vec<String>| -> &'static [String] { Box::leak(v.into_boxed_slice()) };
        let mut g = Gesture::default();
        let click = |g: &mut Gesture, at: [f64; 2], clicks: u32, c: &Ctx| {
            let mut out = g.down(&Pointer { clicks, ..pointer(at) }, c);
            out.extend(g.up(&Pointer { clicks, ..pointer(at) }, c));
            out
        };
        let all = ids(&["img1", "img2", "img3"]);
        // Click on img1 selects the whole outer group A.
        let out = click(&mut g, [100., 80.], 1, &mk_ctx(leak(vec![])));
        assert_eq!(select_of(&out), Some(all.clone()));
        // Double-click enters A and selects B's subtree.
        let out = click(&mut g, [100., 80.], 2, &mk_ctx(leak(all.clone())));
        assert_eq!(g.entered_group(), Some("A"));
        assert_eq!(select_of(&out), Some(ids(&["img1", "img2"])));
        // Again: enters B, img1 alone.
        let out = click(&mut g, [100., 80.], 2, &mk_ctx(leak(ids(&["img1", "img2"]))));
        assert_eq!(g.entered_group(), Some("B"));
        assert_eq!(select_of(&out), Some(ids(&["img1"])));
        // Fully drilled in: the normal item action (focus).
        click(&mut g, [100., 80.], 1, &mk_ctx(leak(ids(&["img1"]))));
        let out = click(&mut g, [100., 80.], 2, &mk_ctx(leak(ids(&["img1"]))));
        assert!(out.contains(&Outcome::FocusToggle("img1".into())), "{out:?}");
        // A click outside leaves; the next click on img1 selects A again.
        click(&mut g, [100., 480.], 1, &mk_ctx(leak(ids(&["img1"]))));
        assert_eq!(g.entered_group(), None);
        let out = click(&mut g, [100., 80.], 1, &mk_ctx(leak(vec![])));
        assert_eq!(select_of(&out), Some(all));
    }

    #[test]
    fn windows_drag_on_a_member_moves_the_whole_group_but_mac_selects_the_member_alone() {
        let (items, groups) = group_click_fixture();
        let refs: Vec<&Node> = items.iter().collect();
        let none: Vec<String> = Vec::new();
        let mut c = ctx(&refs, &none, Tool::Select);
        c.groups = &groups;
        c.canvas_first = true;
        let mut g = Gesture::default();
        // Mac (default platform): member alone.
        let out = g.down(&pointer([100., 80.]), &c);
        assert_eq!(select_of(&out), Some(vec!["img1".to_owned()]));
        g.cancel();
        c.platform = crate::Platform::Windows;
        let out = g.down(&pointer([100., 80.]), &c);
        assert_eq!(select_of(&out).map(|v| v.len()), Some(3));
        match &g.state {
            State::Move { originals, .. } => assert_eq!(originals.len(), 3),
            _ => panic!("expected a move of the whole group"),
        }
    }

    #[test]
    fn double_click_enters_a_locked_group_and_scopes_clicks_and_marquees_until_an_outside_click() {
        let mut a = node(Tool::Rectangle, "a", 0., 0., false);
        let mut b = node(Tool::Rectangle, "b", 300., 0., false);
        let free = node(Tool::Rectangle, "free", 0., 400., false);
        (a.group, b.group) = (Some("g".into()), Some("g".into()));
        let groups: BTreeMap<String, Group> =
            [("g".to_owned(), Group { name: "g".into(), locked: true, ..Default::default() })].into();
        let items = [&a, &b, &free];
        let whole = ["a".to_owned(), "b".to_owned()];
        let mut c = ctx(&items, &whole, Tool::Select);
        c.groups = &groups;
        let mut g = Gesture::default();
        let double = Pointer { clicks: 2, ..pointer([100., 80.]) };
        assert_eq!(g.down(&double, &c), [Outcome::Select(vec!["a".into()])]);
        assert_eq!(g.entered_group(), Some("g"));
        g.cancel();
        // Inside, a click on a member selects that member only.
        let only_a = ["a".to_owned()];
        let mut c = ctx(&items, &only_a, Tool::Select);
        c.groups = &groups;
        let out = g.down(&pointer([400., 80.]), &c);
        assert!(out.contains(&Outcome::Select(vec!["b".into()])), "{out:?}");
        g.cancel();
        assert_eq!(scope_ids(g.entered_group(), &c, vec!["a".into(), "free".into()]), ["a"]);
        // A click outside leaves the group.
        g.down(&pointer([100., 480.]), &c);
        assert_eq!(g.entered_group(), None);
    }

    #[test]
    fn dropping_an_ungrouped_item_inside_a_group_frame_joins_it_unless_turned_off() {
        let mut a = node(Tool::Rectangle, "a", 0., 0., false);
        let mut b = node(Tool::Rectangle, "b", 600., 0., false);
        (a.group, b.group) = (Some("g".into()), Some("g".into()));
        let loose = node(Tool::Rectangle, "loose", 0., 400., false);
        let groups: BTreeMap<String, Group> = [("g".to_owned(), Group { name: "g".into(), ..Default::default() })].into();
        let items = [&a, &b, &loose];
        let selected = ["loose".to_owned()];
        let mut c = ctx(&items, &selected, Tool::Select);
        c.groups = &groups;
        for (on, expect) in [(true, Some("g".to_owned())), (false, None)] {
            let mut g = Gesture::default();
            g.opts.drag_into_groups = on;
            g.down(&pointer([120., 480.]), &c);
            g.moved(&pointer([420., 120.]), &c);
            let up = g.up(&pointer([420., 120.]), &c);
            let [Outcome::Commit(nodes)] = up.as_slice() else { panic!("move commit: {up:?}") };
            assert_eq!(nodes[0].group, expect, "dragIntoGroups={on}");
        }
    }

    #[test]
    fn click_without_move_commits_nothing() {
        let a = node(Tool::Rectangle, "a", 100., 100., false);
        let items = [&a];
        let mut g = Gesture::default();
        assert_eq!(
            g.down(&pointer([150., 150.]), &ctx(&items, &[], Tool::Select)),
            vec![Outcome::Select(vec!["a".into()])],
        );
        assert!(g.up(&pointer([150., 150.]), &ctx(&items, &["a".into()], Tool::Select)).is_empty());
        assert!(!g.active());
    }

    #[test]
    fn move_is_one_commit() {
        let a = node(Tool::Rectangle, "a", 100., 100., false);
        let b = node(Tool::Rectangle, "b", 400., 100., false);
        let items = [&a, &b];
        let sel = vec!["a".into(), "b".into()];
        let c = ctx(&items, &sel, Tool::Select);
        let mut g = Gesture::default();
        assert!(g.down(&pointer([150., 150.]), &c).is_empty());
        for step in 1..=5 {
            let out = g.moved(&pointer([150. + step as f64 * 10., 150. + step as f64 * 4.]), &c);
            assert!(matches!(out.as_slice(), [Outcome::Preview(nodes)] if nodes.len() == 2));
        }
        let committed = g.up(&pointer([200., 170.]), &c);
        assert_eq!(committed.len(), 1);
        let Outcome::Commit(nodes) = &committed[0] else { panic!("expected Commit") };
        assert_eq!((nodes[0].x, nodes[0].y), (150., 120.));
        assert_eq!((nodes[1].x, nodes[1].y), (450., 120.));
        assert!(!g.active());
    }

    #[test]
    fn locked_items_stay_put() {
        let locked = node(Tool::Rectangle, "l", 100., 100., true);
        let unlocked = node(Tool::Rectangle, "u", 400., 100., false);
        let items = [&locked, &unlocked];
        let mut g = Gesture::default();

        let single = vec!["l".into()];
        let c1 = ctx(&items, &single, Tool::Select);
        g.down(&pointer([100., 100.]), &c1);
        assert!(g.moved(&pointer([80., 80.]), &c1).iter().all(|o| !matches!(o, Outcome::Preview(_))));
        assert!(g.up(&pointer([80., 80.]), &c1).iter().all(|o| !matches!(o, Outcome::Commit(_))));

        let both = vec!["l".into(), "u".into()];
        let c2 = ctx(&items, &both, Tool::Select);
        g.down(&pointer([450., 150.]), &c2);
        let up = g.up(&pointer([480., 170.]), &c2);
        assert_eq!(up.len(), 1);
        let Outcome::Commit(nodes) = &up[0] else { panic!("expected Commit") };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, "u");
    }

    #[test]
    fn marquee_selects_contained_items() {
        let inside = node(Tool::Rectangle, "in", 100., 100., false);
        let outside = node(Tool::Rectangle, "out", 500., 500., false);
        let items = [&inside, &outside];
        let c = ctx(&items, &[], Tool::Select);
        let mut g = Gesture::default();
        assert!(g.down(&pointer([50., 50.]), &c).is_empty());
        // The marquee selects live on every move, and release gives the same set.
        assert_eq!(
            g.moved(&pointer([380., 300.]), &c),
            vec![Outcome::Marquee(Some([50., 50., 330., 250.])), Outcome::Select(vec!["in".into()])],
        );
        assert_eq!(
            g.up(&pointer([380., 300.]), &c),
            vec![Outcome::Marquee(None), Outcome::Select(vec!["in".into()])],
        );
        // Once the selection is already live nothing is re-sent; Shift keeps what was selected at the press.
        let live = ["in".to_string()];
        let c_live = ctx(&items, &live, Tool::Select);
        let mut g2 = Gesture::default();
        g2.down(&pointer([50., 50.]), &c_live);
        assert_eq!(g2.moved(&pointer([380., 300.]), &c_live), vec![Outcome::Marquee(Some([50., 50., 330., 250.]))]);
        assert_eq!(
            g2.moved(&pointer([60., 60.]), &c_live),
            vec![Outcome::Marquee(Some([50., 50., 10., 10.])), Outcome::Select(Vec::new())],
            "shrinking the rectangle deselects live",
        );
        let mut shift = pointer([50., 50.]);
        shift.shift = true;
        let base = ["out".to_string()];
        let c_base = ctx(&items, &base, Tool::Select);
        let mut g3 = Gesture::default();
        g3.down(&shift, &c_base);
        shift.at = [380., 300.];
        let moved = g3.moved(&shift, &c_base);
        assert!(moved.contains(&Outcome::Select(vec!["out".into(), "in".into()])), "{moved:?}");

        // Tall narrow marquee (width <= 4px, height > 4px) selects intersecting items.
        assert!(g.down(&pointer([150., 50.]), &c).is_empty());
        assert_eq!(
            g.up(&pointer([152., 280.]), &c),
            vec![Outcome::Marquee(None), Outcome::Select(vec!["in".into()])],
        );
    }

    #[test]
    fn shift_click_toggles() {
        let a = node(Tool::Rectangle, "a", 100., 100., false);
        let b = node(Tool::Rectangle, "b", 400., 100., false);
        let items = [&a, &b];
        let mut p = pointer([450., 150.]);
        p.shift = true;
        let mut g = Gesture::default();
        let sel_a = vec!["a".into()];
        assert_eq!(g.down(&p, &ctx(&items, &sel_a, Tool::Select)), vec![Outcome::Select(vec!["a".into(), "b".into()])]);
        let sel_ab = vec!["a".into(), "b".into()];
        assert_eq!(g.down(&p, &ctx(&items, &sel_ab, Tool::Select)), vec![Outcome::Select(vec!["a".into()])]);
    }

    #[test]
    fn double_click_text_begins_edit() {
        let note = node(Tool::Note, "n1", 100., 100., false);
        let items = [&note];
        let mut p = pointer([150., 150.]);
        p.clicks = 2;
        let mut g = Gesture::default();
        assert_eq!(g.down(&p, &ctx(&items, &[], Tool::Select)), vec![Outcome::BeginEdit("n1".into())]);
        assert!(!g.active());
    }

    #[test]
    fn space_drag_pans() {
        let a = node(Tool::Rectangle, "a", 100., 100., false);
        let items = [&a];
        let mut p = pointer([150., 150.]);
        p.space = true;
        let mut c = ctx(&items, &[], Tool::Select);
        // PureRef (default) keeps Space for Focus image: a Space+left press on an item selects it.
        assert!(!Gesture::default().down(&p, &c).is_empty());
        c.nav.preset = crate::nav::preset("miref");
        let mut g = Gesture::default();
        assert!(g.down(&p, &c).is_empty());
        assert!(g.active());
        assert_eq!(
            g.moved(&pointer([180., 170.]), &c),
            vec![Outcome::Camera(Camera { x: 30., y: 20., zoom: 1., flip_x: false })],
        );
        assert!(g.up(&pointer([180., 170.]), &c).is_empty());
        assert!(!g.active());
    }

    #[test]
    fn invert_flips_wheel_zoom_not_pan() {
        let cam = Camera::default();
        let w = Wheel { at: [400., 300.], dx: 0., dy: -100., ctrl: false, shift: false, alt: false, lines: false, precise: false };
        assert!(wheel_nav(&w, cam, "zoom", false).zoom > 1.0);
        assert!(wheel_nav(&w, cam, "zoom", true).zoom < 1.0);
        let pan = Wheel { shift: true, ..w };
        assert_eq!(wheel_nav(&pan, cam, "zoom", true), wheel_nav(&pan, cam, "zoom", false));
    }

    #[test]
    fn preset_drives_pan_and_drag_zoom() {
        let items: [&Node; 0] = [];
        let sel: [String; 0] = [];
        let mut c = ctx(&items, &sel, Tool::Select);
        let at = |x, y, button, alt| Pointer { at: [x, y], button, shift: false, alt, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None };
        c.nav.preset = crate::nav::preset("maya");
        let mut g = Gesture::default();
        // Maya: plain middle does nothing, Alt+RMB zooms (right = in), invert flips.
        g.down(&at(100., 100., Button::Middle, false), &c);
        assert!(!g.active());
        g.down(&at(100., 100., Button::Right, true), &c);
        let out = g.moved(&at(150., 100., Button::Right, true), &c);
        let Outcome::Camera(z) = out[0] else { panic!() };
        assert!(z.zoom > 1.0);
        g.up(&at(150., 100., Button::Right, true), &c);
        c.nav.invert = true;
        g.down(&at(100., 100., Button::Right, true), &c);
        let Outcome::Camera(z) = g.moved(&at(150., 100., Button::Right, true), &c)[0] else { panic!() };
        assert!(z.zoom < 1.0);
        g.up(&at(150., 100., Button::Right, true), &c);
        g.down(&at(0., 0., Button::Aux, false), &c);
        let Outcome::Camera(p) = g.moved(&at(5., 7., Button::Aux, false), &c)[0] else { panic!() };
        assert_eq!((p.x, p.y), (5., 7.));
    }

    #[test]
    fn wheel_zoom_and_pan_modes() {
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let vertical = Wheel { at: [400., 300.], dx: 0., dy: -100., ctrl: false, shift: false, alt: false, lines: false, precise: false };
        let zoomed = wheel(&vertical, cam, "zoom");
        assert!(zoomed.zoom > 1.0);
        assert_eq!(zoomed.to_world([400., 300.]), [400., 300.]);

        let panned = wheel(&vertical, cam, "pan");
        assert_eq!(panned, Camera { x: 0., y: 100., zoom: 1., flip_x: false });

        let shift_pan = Wheel { shift: true, ..vertical };
        assert_eq!(wheel(&shift_pan, cam, "zoom"), Camera { x: 0., y: 100., zoom: 1., flip_x: false });

        let ctrl_wheel = Wheel { ctrl: true, ..vertical };
        assert!(wheel(&ctrl_wheel, cam, "pan").zoom > zoomed.zoom);

        let two_finger = Wheel { at: [400., 300.], dx: 20., dy: -10., ctrl: false, shift: false, alt: false, lines: false, precise: false };
        assert_eq!(wheel(&two_finger, cam, "zoom"), Camera { x: -20., y: 10., zoom: 1., flip_x: false });
    }

    #[test]
    fn trackpad_scroll_pans_whatever_the_wheel_setting() {
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        // A straight vertical two-finger swipe (dx == 0) used to zoom under the default "zoom" setting.
        let swipe = Wheel { at: [400., 300.], dx: 0., dy: -30., ctrl: false, shift: false, alt: false, lines: false, precise: true };
        for setting in ["zoom", "pan"] {
            assert_eq!(wheel(&swipe, cam, setting), Camera { x: 0., y: 30., zoom: 1., flip_x: false });
        }
    }

    #[test]
    fn ctrl_or_cmd_trackpad_scroll_zooms_at_cursor() {
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let swipe = Wheel { at: [400., 300.], dx: 0., dy: -30., ctrl: true, shift: false, alt: false, lines: false, precise: true };
        let zoomed = wheel(&swipe, cam, "pan");
        assert!(zoomed.zoom > 1.0);
        assert_eq!(zoomed.to_world([400., 300.]), [400., 300.]);
    }

    #[test]
    fn notched_wheel_follows_the_setting_in_line_units() {
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let notch = Wheel { at: [400., 300.], dx: 0., dy: -1., ctrl: false, shift: false, alt: false, lines: true, precise: false };
        assert!(wheel(&notch, cam, "zoom").zoom > 1.0);
        assert_eq!(wheel(&notch, cam, "pan"), Camera { x: 0., y: 16., zoom: 1., flip_x: false });
    }

    #[test]
    fn crop_mode_interior_drag_pans_image_and_keeps_frame_fixed() {
        let mut image = node(Tool::Rectangle, "image", 100., 100., false);
        image.kind = Kind::Image;
        image.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let items = [&image];
        let selected = ["image".into()];
        let mut context = ctx(&items, &selected, Tool::Select);
        context.crop_mode = true;
        let mut gesture = Gesture::default();

        // The center is clear of all eight handles of the fixed 240×160 frame.
        assert!(gesture.down(&pointer([220., 180.]), &context).is_empty());
        let preview = gesture.moved(&pointer([268., 164.]), &context);
        let [Outcome::Preview(nodes)] = preview.as_slice() else { panic!("expected crop-pan preview") };
        assert_eq!((nodes[0].x, nodes[0].y, nodes[0].width, nodes[0].height), (100., 100., 240., 160.));
        let committed = gesture.up(&pointer([268., 164.]), &context);
        let [Outcome::Commit(final_nodes)] = committed.as_slice() else { panic!("expected crop-pan commit") };
        assert_eq!(nodes, final_nodes);
        // The image follows the drag inside the frame, moving the source crop by [-0.1, 0.05].
        for (a, e) in final_nodes[0].crop.unwrap().iter().zip([0.15, 0.30, 0.5, 0.5]) {
            assert!((a - e).abs() < 1e-9, "actual={:?}", final_nodes[0].crop);
        }
    }

    #[test]
    fn held_keys_track_one_letter_and_clear() {
        let mut held = HeldKeys::default();
        assert!(!held.key_down("x") && !held.key_down("shift") && held.get().is_none());
        assert!(held.key_down("V"));
        assert_eq!(held.get(), Some('v'));
        held.key_up("z");
        assert_eq!(held.get(), Some('v'), "another key-up keeps V");
        held.key_up("v");
        assert_eq!(held.get(), None);
        // Blur, focus loss, pointer up/cancel and modals all clear a letter whose key-up was missed.
        held.key_down("z");
        held.clear();
        assert_eq!(held.get(), None);
    }

    #[test]
    fn held_letters_drive_pureref_left_drags() {
        let mut img = node(Tool::Rectangle, "img", 100., 100., false);
        img.kind = Kind::Image;
        let items = [&img];
        let mut c = ctx(&items, &[], Tool::Select);
        let mut p = pointer([150., 150.]);
        // Z + left drag zooms the camera.
        p.held = Some('z');
        let mut g = Gesture::default();
        assert!(g.down(&p, &c).is_empty());
        assert!(matches!(g.state, State::Zoom { .. }));
        // S + left press starts a live colour probe (mode 3) and finishes on release.
        p.held = Some('s');
        let mut sg = Gesture::default();
        assert_eq!(sg.down(&p, &c), vec![Outcome::PickPixel([150., 150.], 3)]);
        assert!(sg.is_color_probe());
        assert_eq!(sg.up(&p, &c), vec![Outcome::FinishColorProbe]);
        // Other tools ignore held letters.
        c.tool = Tool::Rectangle;
        assert_eq!(Gesture::default().down(&p, &c), vec![Outcome::Place(c.camera.to_world([150., 150.]))]);
    }

    #[test]
    fn right_drag_is_left_to_the_shell_under_pureref() {
        let items: [&Node; 0] = [];
        let c = ctx(&items, &[], Tool::Select);
        let mut p = pointer([150., 150.]);
        p.button = Button::Right;
        let mut g = Gesture::default();
        assert!(g.down(&p, &c).is_empty());
        assert!(!g.active(), "MoveWindow leaves the canvas camera alone");
    }

    #[test]
    fn held_v_drag_outside_crop_mode_pans_cropped_image_and_skips_uncropped() {
        let mut cropped = node(Tool::Rectangle, "cropped", 100., 100., false);
        cropped.kind = Kind::Image;
        cropped.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let mut uncropped = node(Tool::Rectangle, "full", 400., 100., false);
        uncropped.kind = Kind::Image;
        let items = [&cropped, &uncropped];
        let mut c = ctx(&items, &[], Tool::Select);
        let mut g = Gesture::default();

        // Held-V drag (PureRef pan cropping) on unselected cropped image selects it and pans its crop in one commit.
        let mut down = pointer([220., 180.]);
        down.held = Some('v');
        assert_eq!(g.down(&down, &c), vec![Outcome::Select(vec!["cropped".into()])]);
        let mut moved = pointer([268., 180.]);
        moved.held = Some('v');
        assert!(matches!(g.moved(&moved, &c).as_slice(), [Outcome::Preview(n)] if (n[0].x, n[0].y) == (100., 100.)));
        let up = g.up(&moved, &c);
        let [Outcome::Commit(nodes)] = up.as_slice() else { panic!("expected crop-pan commit") };
        assert_eq!((nodes[0].x, nodes[0].y, nodes[0].width, nodes[0].height), (100., 100., 240., 160.));
        assert!((nodes[0].crop.unwrap()[0] - 0.15).abs() < 1e-9);

        // Held V on an uncropped image outside crop mode falls through to normal Move.
        let mut down_full = pointer([450., 150.]);
        down_full.held = Some('v');
        assert_eq!(g.down(&down_full, &c), vec![Outcome::Select(vec!["full".into()])]);
        assert!(g.is_moving());

        // Option/Alt + left drag on an item pans the camera in every preset (PureRef: no Hand tool needed).
        let mut alt = pointer([220., 180.]);
        alt.alt = true;
        for preset in crate::nav::PRESETS {
            c.nav.preset = preset;
            let mut g = Gesture::default();
            assert!(g.down(&alt, &c).is_empty(), "{}", preset.id);
            assert!(matches!(g.state, State::Pan { .. }), "{}: Option-drag pans", preset.id);
        }
    }

    #[test]
    fn shape_line_and_arrow_drag_and_click_creation() {
        let target = node(Tool::Rectangle, "rect1", 50., 50., false);
        let items = [&target];
        let mut g = Gesture::default();

        // Dragging ShapeTool::Line creates a 2-point Path without connector bindings.
        let mut c_line = ctx(&items, &[], Tool::Rectangle);
        c_line.shape_tool = crate::tool::ShapeTool::Line;
        assert!(g.down(&pointer([100., 100.]), &c_line).is_empty());
        assert!(matches!(g.state, State::Create { tool: Tool::Rectangle, line: true, .. }));
        let preview = g.moved(&pointer([220., 160.]), &c_line);
        let [Outcome::Preview(pnodes)] = preview.as_slice() else { panic!("expected line preview") };
        assert_eq!(pnodes[0].kind, Kind::Path);
        assert_eq!(pnodes[0].points.len(), 2);
        let up = g.up(&pointer([220., 160.]), &c_line);
        let [Outcome::Commit(cnodes)] = up.as_slice() else { panic!("expected line commit") };
        assert_eq!(cnodes[0].kind, Kind::Path);
        assert_eq!(cnodes[0].points, vec![[0., 0.], [120., 60.]]);
        assert_eq!(cnodes[0].start_binding, None);
        assert_eq!(cnodes[0].end_binding, None);
        assert_eq!(cnodes[0].end_head, None);

        // Clicking without dragging with ShapeTool::Arrow creates nothing (see the click-vs-drag test).
        let mut c_arrow = ctx(&items, &[], Tool::Rectangle);
        c_arrow.shape_tool = crate::tool::ShapeTool::Arrow;
        assert!(g.down(&pointer([300., 200.]), &c_arrow).is_empty());
        let up_click = g.up(&pointer([302., 201.]), &c_arrow);
        assert!(matches!(up_click.as_slice(), [Outcome::Preview(p)] if p.is_empty()));
    }

    #[test]
    fn create_tools_ignore_a_click_and_keep_working_at_any_zoom() {
        let items: [&Node; 0] = [];
        for zoom in [0.1, 1.0, 8.0] {
            // (tool, shape tool, draw session): a line, an arrow and a drawn box shape.
            for (tool, shape, session) in [
                (Tool::Rectangle, crate::tool::ShapeTool::Line, false),
                (Tool::Rectangle, crate::tool::ShapeTool::Arrow, false),
                (Tool::Rectangle, crate::tool::ShapeTool::Rectangle, true),
                (Tool::Ellipse, crate::tool::ShapeTool::Ellipse, true),
            ] {
                let mut c = ctx(&items, &[], tool);
                c.shape_tool = shape;
                c.draw_session = session;
                c.camera.zoom = zoom;
                let mut g = Gesture::default();
                let at = |dx: f64, dy: f64| pointer([200. + dx, 200. + dy]);
                // A 3 px wobble: nothing is previewed or created.
                g.down(&at(0., 0.), &c);
                let mv = g.moved(&at(3., 0.), &c);
                assert!(mv.iter().all(|o| !matches!(o, Outcome::Preview(p) if !p.is_empty())), "{shape:?} z{zoom}");
                let up = g.up(&at(3., 0.), &c);
                assert!(up.iter().all(|o| !matches!(o, Outcome::Commit(_))), "{shape:?} z{zoom} click created");
                assert!(!g.active());
                // The next real drag (30 px) still creates.
                g.down(&at(0., 0.), &c);
                g.moved(&at(30., 20.), &c);
                let up = g.up(&at(30., 20.), &c);
                assert!(matches!(up.as_slice(), [Outcome::Commit(n)] if n.len() == 1), "{shape:?} z{zoom} drag");
                // Escape (cancel) mid-drag drops it.
                g.down(&at(0., 0.), &c);
                g.moved(&at(30., 20.), &c);
                let cancel = g.cancel();
                assert!(matches!(cancel.as_slice(), [Outcome::Preview(p)] if p.is_empty()));
                assert!(g.up(&at(30., 20.), &c).iter().all(|o| !matches!(o, Outcome::Commit(_))));
            }
        }
        assert!(crate::tool::is_create_drag([0., 0.], [4., 0.]));
        assert!(!crate::tool::is_create_drag([0., 0.], [2., 2.]));
    }

    #[test]
    fn param_handle_drag_updates_corner_radius_star_inner_and_external_tail() {
        // 1. SpeechBubble external tail tip (outside [0..w, 0..h]) is hit-tested before select::hit_at.
        let mut bubble = node(Tool::Rectangle, "b1", 100., 100., false);
        bubble.shape = Some(ref_editor::ShapeKind::SpeechBubble);
        bubble.tail = Some([0.25, 1.25]); // world [160, 300], outside [100..340, 100..260]
        let items = [&bubble];
        let sel = vec!["b1".into()];
        let c = ctx(&items, &sel, Tool::Select);
        let mut g = Gesture::default();
        assert!(g.down(&pointer([160., 300.]), &c).is_empty());
        assert!(matches!(g.state, State::ParamHandle { kind: crate::markup::ParamHandleKind::TailTip, .. }));
        let prev = g.moved(&pointer([220., 340.]), &c);
        let [Outcome::Preview(pnodes)] = prev.as_slice() else { panic!("expected tail preview") };
        assert_eq!(pnodes[0].tail, Some([0.5, 1.5]));
        let up = g.up(&pointer([220., 340.]), &c);
        let [Outcome::Commit(cnodes)] = up.as_slice() else { panic!("expected tail commit") };
        assert_eq!(cnodes[0].tail, Some([0.5, 1.5]));

        // 2. RoundedRect corner radius handle at [x + r, y].
        let mut rr = node(Tool::Rectangle, "rr1", 100., 100., false);
        rr.shape = Some(ref_editor::ShapeKind::RoundedRect);
        rr.corner_radius = Some(20.0);
        let items_rr = [&rr];
        let sel_rr = vec!["rr1".into()];
        let c_rr = ctx(&items_rr, &sel_rr, Tool::Select);
        assert!(g.down(&pointer([120., 100.]), &c_rr).is_empty());
        assert!(matches!(g.state, State::ParamHandle { kind: crate::markup::ParamHandleKind::CornerRadius, .. }));
        let up_rr = g.up(&pointer([145., 100.]), &c_rr);
        let [Outcome::Commit(rr_nodes)] = up_rr.as_slice() else { panic!("expected corner_radius commit") };
        assert_eq!(rr_nodes[0].corner_radius, Some(45.0));

        // 3. Star inner vertex handle drags shape_ratio.
        let mut star = node(Tool::Rectangle, "s1", 100., 100., false);
        star.shape = Some(ref_editor::ShapeKind::Star);
        star.shape_points = Some(5);
        star.shape_ratio = Some(0.45);
        let (_, local_h) = crate::markup::shape_param_handle(&star).unwrap();
        let handle_world = [star.x + local_h[0], star.y + local_h[1]];
        let items_s = [&star];
        let sel_s = vec!["s1".into()];
        let c_s = ctx(&items_s, &sel_s, Tool::Select);
        assert!(g.down(&pointer(handle_world), &c_s).is_empty());
        assert!(matches!(g.state, State::ParamHandle { kind: crate::markup::ParamHandleKind::StarInner, .. }));
        let cx = star.x + star.width * 0.5;
        let cy = star.y + star.height * 0.5;
        let target_pt = [cx + (handle_world[0] - cx) * 1.5, cy + (handle_world[1] - cy) * 1.5];
        let up_s = g.up(&pointer(target_pt), &c_s);
        let [Outcome::Commit(s_nodes)] = up_s.as_slice() else { panic!("expected star ratio commit") };
        assert!(s_nodes[0].shape_ratio.unwrap() > 0.6);
    }

    #[test]
    fn double_click_shape_begins_text_edit() {
        let rect = node(Tool::Rectangle, "r1", 100., 100., false);
        let ellipse = node(Tool::Ellipse, "e1", 400., 100., false);
        let items = [&rect, &ellipse];
        let mut p_rect = pointer([150., 150.]);
        p_rect.clicks = 2;
        let mut g = Gesture::default();
        assert_eq!(g.down(&p_rect, &ctx(&items, &[], Tool::Select)), vec![Outcome::BeginEdit("r1".into())]);
        assert!(!g.active());

        let mut p_ell = pointer([450., 150.]);
        p_ell.clicks = 2;
        let mut c_coarse = ctx(&items, &[], Tool::Select);
        c_coarse.coarse = true;
        assert_eq!(g.down(&p_ell, &c_coarse), vec![Outcome::BeginEdit("e1".into())]);
    }

    #[test]
    fn dragging_a_side_away_from_its_midpoint_scales_uniformly_from_the_opposite_side() {
        let media = |id: &str, kind: Kind, x: f64| {
            let mut n = node(Tool::Rectangle, id, x, 100., false);
            n.kind = kind;
            n
        };
        // (selected items, selection ids): a single image, a GIF and a two-item multi-selection.
        let cases = [
            (vec![media("i", Kind::Image, 100.)], "single image"),
            (vec![media("g", Kind::Gif, 100.)], "gif"),
            (vec![media("a", Kind::Image, 100.), media("b", Kind::Video, 400.)], "multi-selection"),
        ];
        for (nodes, case) in cases {
            let items: Vec<&Node> = nodes.iter().collect();
            let selection: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
            let c = ctx(&items, &selection, Tool::Select);
            let right = nodes.iter().map(|n| n.x + n.width).fold(f64::MIN, f64::max);
            let (left, top, bottom) = (100., 100., 260.);
            let mut g = Gesture::default();
            // 30 px below the top edge: well off the midpoint handle.
            assert!(g.down(&pointer([right - 2., top + 30.]), &c).is_empty(), "{case}");
            assert!(matches!(g.state, State::Resize { handle: select::Handle::Right, .. }), "{case}");
            let up = g.up(&pointer([right + 98., top + 30.]), &c);
            let [Outcome::Commit(out)] = up.as_slice() else { panic!("{case}: expected a commit") };
            let scale = (out[0].width / nodes[0].width).max(out[0].height / nodes[0].height);
            assert!(scale > 1.1, "{case}: grew by {scale}");
            let span = right - left;
            for (before, after) in nodes.iter().zip(out) {
                assert!((after.width / before.width - after.height / before.height).abs() < 1e-9, "{case}: aspect kept");
                assert!((after.width / before.width - (span + 100.) / span).abs() < 1e-9, "{case}: one uniform scale");
            }
            // The left side stays where it was; the box is centred on its old middle vertically.
            let min_x = out.iter().map(|n| n.x).fold(f64::MAX, f64::min);
            assert!((min_x - left).abs() < 1e-9, "{case}: left edge anchored");
            let mid = (top + bottom) / 2.;
            let (lo, hi) = out.iter().fold((f64::MAX, f64::MIN), |(lo, hi), n| (lo.min(n.y), hi.max(n.y + n.height)));
            assert!(((lo + hi) / 2. - mid).abs() < 1e-9, "{case}: vertical centre kept");
        }
    }

    #[test]
    fn param_handle_does_not_steal_closer_resize_handles_on_desktop_or_touch() {
        let mut rr = node(Tool::Rectangle, "rr", 100., 100., false);
        rr.width = 200.;
        rr.height = 120.;
        rr.shape = Some(ref_editor::ShapeKind::RoundedRect);
        rr.corner_radius = Some(16.0);
        let items = [&rr];
        let sel = vec!["rr".into()];

        // 1. Coarse (touch) pointer: tapping TopLeft [100, 100] wins over CornerRadius [116, 100];
        // tapping directly on CornerRadius [116, 100] still grabs CornerRadius.
        let mut c_touch = ctx(&items, &sel, Tool::Select);
        c_touch.coarse = true;
        let mut g = Gesture::default();
        assert!(g.down(&pointer([100., 100.]), &c_touch).is_empty());
        assert!(matches!(g.state, State::Resize { handle: select::Handle::TopLeft, .. }));
        g.cancel();
        assert!(g.down(&pointer([116., 100.]), &c_touch).is_empty());
        assert!(matches!(g.state, State::ParamHandle { kind: crate::markup::ParamHandleKind::CornerRadius, .. }));
        g.cancel();

        // 2. Desktop zoom <= 0.5 (corner_radius * zoom == 8 px <= hit_radius): clicking TopLeft wins.
        let mut c_zoom = ctx(&items, &sel, Tool::Select);
        c_zoom.camera = Camera { x: 0., y: 0., zoom: 0.5, flip_x: false };
        let tl_screen = c_zoom.camera.to_screen([100., 100.]);
        assert!(g.down(&pointer(tl_screen), &c_zoom).is_empty());
        assert!(matches!(g.state, State::Resize { handle: select::Handle::TopLeft, .. }));
        g.cancel();

        // 3. Pill shape (corner_radius == width / 2): clicking [x + w/2, y] grabs Handle::Top.
        let mut pill = rr.clone();
        pill.width = 100.;
        pill.height = 100.;
        pill.corner_radius = Some(50.0);
        let pill_items = [&pill];
        let c_pill = ctx(&pill_items, &sel, Tool::Select);
        assert!(g.down(&pointer([150., 100.]), &c_pill).is_empty());
        assert!(matches!(g.state, State::Resize { handle: select::Handle::Top, .. }));
        g.cancel();

        // 4. Coarse pointer caps param handle radius by short_side / 4.0 on tiny shapes.
        let mut tiny = rr.clone();
        tiny.width = 40.;
        tiny.height = 40.;
        tiny.corner_radius = Some(16.0);
        let tiny_items = [&tiny];
        let mut c_tiny = ctx(&tiny_items, &sel, Tool::Select);
        c_tiny.coarse = true;
        // short_side / 4.0 = 10 px; [116, 115] is 15 px from CornerRadius [116, 100] (<= 22 px uncapped, > 10 px capped).
        assert!(handle_hit_at(&tiny, &c_tiny.camera, [116., 115.], select::handle_metrics(true), true).is_none());
    }

    #[test]
    fn freehand_long_stroke_bounds_preview_work_and_matches_release() {
        let items: [&Node; 0] = [];
        let mut c = ctx(&items, &[], Tool::Draw);
        c.draw_mode = DrawMode::Highlighter;
        let mut g = Gesture::default();
        // Monotone stroke from its own bottom-left corner, so the node origin never moves.
        let point_at = |i: usize| -> [f64; 2] {
            let x = i as f64 * 1.8;
            [x, 0.0005 * x * x + (i % 3) as f64 * 0.3]
        };

        let down = g.down(&pointer(point_at(0)), &c);
        assert!(matches!(down.as_slice(), [Outcome::Preview(n)] if n[0].points.len() == 2), "dot preview on down");
        let mut last_preview = None;
        for i in 1..5_000usize {
            let out = g.moved(&pointer(point_at(i)), &c);
            let State::Create { preview: Some(cache), .. } = &g.state else { panic!("freehand preview cache") };
            // Deterministic work bound: only the live tail is re-translated per move.
            assert!(i < 8 || cache.last_translated <= 200, "i={i} re-translated {}", cache.last_translated);
            let [Outcome::Preview(nodes)] = out.as_slice() else { panic!("expected preview") };
            last_preview = Some(nodes[0].clone());
            // Repeating the same position is free: no preview rebuild at all.
            if i == 4_000 {
                assert!(g.moved(&pointer(point_at(i)), &c).is_empty());
            }
        }
        let last_pt = point_at(4_999);
        let committed_out = g.up(&pointer(last_pt), &c);
        let [Outcome::Commit(cnodes)] = committed_out.as_slice() else { panic!("expected commit") };
        let preview = last_preview.unwrap();
        let committed = &cnodes[0];
        assert_eq!((preview.x, preview.y, preview.width, preview.height), (committed.x, committed.y, committed.width, committed.height));
        assert_eq!(preview.points, committed.points, "incremental preview == full rebuild at commit");
        let end = committed.points.last().unwrap();
        assert_eq!([committed.x + end[0], committed.y + end[1]], last_pt);
    }

    #[test]
    fn ink_gesture_switches_to_a_straight_line_with_shift() {
        let context = ctx(&[], &[], Tool::Draw);
        let mut gesture = Gesture::default();
        assert!(matches!(gesture.down(&pointer([10., 10.]), &context).as_slice(), [Outcome::LiveInk]));
        assert!(matches!(gesture.moved(&pointer([35., 40.]), &context).as_slice(), [Outcome::LiveInk]));
        let end = pointer([70., 25.]);
        let line = gesture.moved(&Pointer { shift: true, ..end }, &context);
        let [Outcome::LiveInk, Outcome::Preview(items)] = line.as_slice() else {
            panic!("the live overlay should clear when the line preview replaces it");
        };
        // PureRef `⇧`: the straight line snaps to the nearest 45° (here horizontal) and keeps its length.
        let snapped = [[0., 0.], [60f64.hypot(15.), 0.]];
        let near = |pts: &[[f64; 2]]| pts.len() == 2 && pts.iter().zip(snapped).all(|(a, b)| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9);
        assert!(near(&items[0].points), "{:?}", items[0].points);
        let result = gesture.up(&end, &context);
        let [Outcome::Commit(items)] = result.as_slice() else { panic!("expected a line") };
        assert!(items[0].ink.is_none() && items[0].pressures.is_none());
        assert!(near(&items[0].points), "{:?}", items[0].points);
    }

    #[test]
    fn styled_pen_keeps_its_dashes_or_head_with_either_device() {
        use ref_editor::{LineEnd, StrokeStyle};
        for real_pressure in [false, true] {
            for dashed in [false, true] {
                let slot = DrawMode::Pen.slot();
                let mut defaults = crate::tool::ToolStyleDefaults::for_slot(slot);
                if dashed {
                    defaults.stroke_style = StrokeStyle::Dashed;
                } else {
                    defaults.end_head = LineEnd::Arrow;
                }
                let defaults = BTreeMap::from([(slot.into(), defaults)]);
                let mut context = ctx(&[], &[], Tool::Draw);
                context.tool_defaults = &defaults;
                let mut gesture = Gesture::default();
                for i in 0..5 {
                    let sample = Pointer {
                        pressure: real_pressure.then_some((i + 1) as f32 / 5.0),
                        ..pointer([f64::from(i) * 20.0, 0.0])
                    };
                    let events = if i == 0 { gesture.down(&sample, &context) } else { gesture.moved(&sample, &context) };
                    assert!(matches!(events.as_slice(), [Outcome::Preview(_)]));
                }
                let result = gesture.up(&pointer([100., 0.]), &context);
                let [Outcome::Commit(items)] = result.as_slice() else { panic!("expected styled stroke") };
                let stroke = &items[0];
                assert!(stroke.ink.is_none() && stroke.pressures.is_none());
                if dashed {
                    assert_eq!(stroke.stroke_style, StrokeStyle::Dashed);
                    let raw = vec![stroke.points.iter().map(|p| p.map(|x| x as f32)).collect()];
                    let dashes = crate::markup::expand_stroke_style(
                        &raw, stroke.stroke_style, stroke.stroke_width as f32, "styled-pen", false,
                    );
                    assert!(dashes.len() > 1);
                    assert!(crate::markup::path_fill_contours(stroke, &dashes).is_empty());
                } else {
                    assert_eq!(stroke.heads()[1], LineEnd::Arrow);
                    assert!(!crate::heads::shapes(stroke).is_empty());
                }
            }
        }
    }

    #[test]
    fn freehand_ignores_non_finite_samples_and_keeps_tap_dot() {
        let items: [&Node; 0] = [];
        let c = ctx(&items, &[], Tool::Draw);
        let mut g = Gesture::default();
        g.down(&pointer([10.0, 10.0]), &c);
        assert!(g.moved(&pointer([f64::NAN, 10.0]), &c).is_empty());
        let out = g.up(&pointer([f64::NAN, 10.0]), &c);
        let [Outcome::Commit(nodes), Outcome::LiveInk] = out.as_slice() else { panic!("expected commit") };
        let node = &nodes[0];
        assert!(node.x.is_finite() && node.y.is_finite());
        assert_eq!(node.points, [[0.0, 0.0], [0.0, 0.0]]);

        // A non-finite pointer-down starts nothing.
        let mut g = Gesture::default();
        assert!(g.down(&pointer([f64::NAN, 0.0]), &c).is_empty());
        assert!(!g.active());
    }

    #[test]
    fn pen_style_dotted_and_arrow_commit_styled_path_while_solid_commits_ink() {
        use ref_editor::{LineEnd, StrokeStyle};
        let items: [&Node; 0] = [];
        for (style, end_head, expect_ink) in [
            (StrokeStyle::Solid, LineEnd::None, true),
            (StrokeStyle::Dotted, LineEnd::None, false),
            (StrokeStyle::Solid, LineEnd::Arrow, false),
        ] {
            let mut defaults = BTreeMap::new();
            defaults.insert(
                DrawMode::Pen.slot().into(),
                crate::tool::ToolStyleDefaults {
                    stroke_style: style,
                    end_head,
                    ..crate::tool::ToolStyleDefaults::for_slot(DrawMode::Pen.slot())
                },
            );
            let mut context = ctx(&items, &[], Tool::Draw);
            context.tool_defaults = &defaults;
            let mut g = Gesture::default();
            g.down(&pointer([10., 10.]), &context);
            g.moved(&pointer([60., 10.]), &context);
            g.moved(&pointer([110., 30.]), &context);
            let out = g.up(&pointer([150., 40.]), &context);
            let stroke = out.iter().find_map(|o| match o {
                Outcome::Commit(nodes) => nodes.first(),
                _ => None,
            }).expect("committed stroke");
            assert_eq!(stroke.kind, Kind::Path);
            assert_eq!(stroke.ink.is_some(), expect_ink, "{style:?}/{end_head:?}");
            assert_eq!(stroke.stroke_style, style);
            assert_eq!(stroke.heads()[1], end_head);
        }
    }

    #[test]
    fn draw_session_bounded_shape_drags_instead_of_placing() {
        let items: [&Node; 0] = [];
        let mut outside = ctx(&items, &[], Tool::Ellipse);
        outside.shape_tool = crate::tool::ShapeTool::Ellipse;
        outside.draw_session = false;
        assert!(matches!(
            Gesture::default().down(&pointer([40., 40.]), &outside).as_slice(),
            [Outcome::Place(_)]
        ));

        let mut inside = ctx(&items, &[], Tool::Ellipse);
        inside.shape_tool = crate::tool::ShapeTool::Ellipse;
        inside.draw_session = true;
        let mut g = Gesture::default();
        assert!(g.down(&pointer([40., 50.]), &inside).is_empty());
        assert!(matches!(g.moved(&pointer([160., 130.]), &inside).as_slice(), [Outcome::Preview(_)]));
        let out = g.up(&pointer([160., 130.]), &inside);
        let [Outcome::Commit(nodes)] = out.as_slice() else { panic!("expected drag-drawn ellipse") };
        let ellipse = &nodes[0];
        assert_eq!(ellipse.kind, Kind::Ellipse);
        assert!(ellipse.points.is_empty());
        assert!((ellipse.width - 120.).abs() < 1e-6);
        assert!((ellipse.height - 80.).abs() < 1e-6);
    }

    #[test]
    fn modifier_drags_flip_opacity_scale_preserve_asset_and_empty_canvas_pans() {
        let asset_hash = "a".repeat(64);
        let mut img = node(Tool::Rectangle, "img", 100., 100., false);
        img.kind = Kind::Image;
        img.width = 200.;
        img.height = 100.;
        img.asset = Some(asset_hash.clone());
        let mut txt = node(Tool::Text, "txt", 400., 100., false);
        txt.width = 100.;
        txt.height = 40.;
        let mut locked = node(Tool::Rectangle, "locked", 700., 100., true);
        locked.kind = Kind::Image;
        let items = [&img, &txt, &locked];
        let c = ctx(&items, &[], Tool::Select);

        // 1. ⌥⇧ Flip on unselected item: selects it, flips past 24 px, un-flips back inside, commits once past 24 px.
        let mut g = Gesture::default();
        let mut down = pointer([150., 150.]);
        down.alt = true;
        down.shift = true;
        assert_eq!(g.down(&down, &c), vec![Outcome::Select(vec!["img".into()])]);
        let mut past = down;
        past.at = [180., 155.];
        let prev = g.moved(&past, &c);
        assert!(matches!(prev.as_slice(), [Outcome::Preview(n)] if n[0].flip_x && !n[0].flip_y && n[0].asset.as_deref() == Some(asset_hash.as_str())));
        let mut back = down;
        back.at = [160., 150.];
        assert!(matches!(g.moved(&back, &c).as_slice(), [Outcome::Preview(n)] if !n[0].flip_x));
        // Releasing back inside clears preview and commits nothing.
        assert_eq!(g.up(&back, &c), vec![Outcome::Preview(Vec::new())]);
        // Vertical flip past 24 px commits once and leaves asset untouched.
        assert_eq!(g.down(&down, &c), vec![Outcome::Select(vec!["img".into()])]);
        let mut vert = down;
        vert.at = [155., 185.];
        assert!(matches!(g.moved(&vert, &c).as_slice(), [Outcome::Preview(n)] if n[0].flip_y && !n[0].flip_x));
        let commit = g.up(&vert, &c);
        let [Outcome::Commit(flipped)] = commit.as_slice() else { panic!("expected flip commit") };
        assert!(flipped[0].flip_y && !flipped[0].flip_x);
        assert_eq!(flipped[0].asset.as_deref(), Some(asset_hash.as_str()));

        // Multi-selection ⌥⇧ flip uses transform::flip_about the selection centre.
        let sel_both = vec!["img".into(), "txt".into()];
        let c_both = ctx(&items, &sel_both, Tool::Select);
        assert!(g.down(&down, &c_both).is_empty());
        assert!(matches!(g.moved(&past, &c_both).as_slice(), [Outcome::Preview(_)]));
        let commit_both = g.up(&past, &c_both);
        let [Outcome::Commit(both)] = commit_both.as_slice() else { panic!("expected multi flip commit") };
        assert_eq!(both.len(), 2);
        assert!(both[0].flip_x && both[1].flip_x);
        assert!(both[0].x > both[1].x, "horizontal flip_about swaps left/right positions");

        // 2. ⌥⇧⌘ Opacity: opacity = original + dx / 200 px, clamped to 0..=1, asset unchanged.
        let mut op_down = down;
        op_down.cmd = true;
        assert_eq!(g.down(&op_down, &c), vec![Outcome::Select(vec!["img".into()])]);
        let mut op_move = op_down;
        op_move.at = [70., 150.]; // dx = -80 -> -0.4 -> 0.6
        let op_prev = g.moved(&op_move, &c);
        let [Outcome::Preview(op_nodes)] = op_prev.as_slice() else { panic!("expected opacity preview") };
        assert!((op_nodes[0].opacity - 0.6).abs() < 1e-9);
        assert_eq!(op_nodes[0].asset.as_deref(), Some(asset_hash.as_str()));
        let op_commit = g.up(&op_move, &c);
        let [Outcome::Commit(op_final)] = op_commit.as_slice() else { panic!("expected opacity commit") };
        assert!((op_final[0].opacity - 0.6).abs() < 1e-9);
        assert_eq!(op_final[0].asset.as_deref(), Some(asset_hash.as_str()));

        // 3. ⌥⌘ Scale: uniform about selection centre via resize.rs (text_scale scales too), asset unchanged.
        let mut sc_down = pointer([150., 150.]);
        sc_down.alt = true;
        sc_down.cmd = true;
        assert!(g.down(&sc_down, &c_both).is_empty());
        let mut sc_move = sc_down;
        sc_move.at = [250., 150.]; // right zooms in (factor > 1)
        let sc_prev = g.moved(&sc_move, &c_both);
        let [Outcome::Preview(sc_nodes)] = sc_prev.as_slice() else { panic!("expected scale preview") };
        assert!(sc_nodes[0].width > img.width && sc_nodes[1].text_scale > 1.0);
        let sc_commit = g.up(&sc_move, &c_both);
        let [Outcome::Commit(sc_final)] = sc_commit.as_slice() else { panic!("expected scale commit") };
        assert_eq!(sc_final[0].asset.as_deref(), Some(asset_hash.as_str()));
        let orig_center = transform::center(&transform::group_frame([&img, &txt].into_iter()));
        let new_center = transform::center(&transform::group_frame(sc_final.iter()));
        assert!((orig_center[0] - new_center[0]).abs() < 1e-6 && (orig_center[1] - new_center[1]).abs() < 1e-6);

        // 4. ⌥⇧ on empty canvas still pans with PureRef preset.
        let mut empty = down;
        empty.at = [10., 10.];
        assert!(g.down(&empty, &c).is_empty());
        assert!(matches!(g.state, State::Pan { .. }));

        // 5. Locked item and read-only board start nothing for modifier drags.
        let mut on_locked = down;
        on_locked.at = [750., 150.];
        assert!(g.down(&on_locked, &c).is_empty());
        assert!(!g.active());

        let mut ro = ctx(&items, &[], Tool::Select);
        ro.read_only = true;
        ro.nav.preset = crate::nav::preset("miref");
        assert!(g.down(&op_down, &ro).is_empty());
        assert!(matches!(g.state, State::Pan { .. }), "read-only never starts ModDrag");
    }

    #[test]
    fn modifier_drag_on_empty_canvas_acts_on_selection_and_keeps_it() {
        // PureRef: ⌘ / ⇧⌘ / ⌥⌘ / ⌥⇧ / ⌥⇧⌘ drags act on the current selection wherever the press lands.
        let mut img = node(Tool::Rectangle, "img", 100., 100., false); // centre [150, 150]
        (img.kind, img.width, img.height) = (Kind::Image, 100., 100.);
        let items = [&img];
        let sel = ["img".to_string()];
        let c = ctx(&items, &sel, Tool::Select);
        let press = [400., 150.]; // empty canvas, angle 0 around the centre
        type Check = fn(&Node) -> bool;
        let cases: [(&str, [bool; 3], [f64; 2], Check); 5] = [
            // (name, [cmd, alt, shift], move to, expected committed node)
            ("rotate", [true, false, false], [150., 400.], |n| (n.rotation - 90.).abs() < 1e-6),
            ("snapped rotate", [true, false, true], [150. + 250. * 88f64.to_radians().cos(), 150. + 250. * 88f64.to_radians().sin()],
                |n| (n.rotation - 90.).abs() < 1e-6),
            ("scale", [true, true, false], [500., 150.], |n| n.width > 100. && (n.x + n.width / 2. - 150.).abs() < 1e-6),
            ("flip", [false, true, true], [430., 150.], |n| n.flip_x && !n.flip_y),
            ("opacity", [true, true, true], [320., 150.], |n| (n.opacity - 0.6).abs() < 1e-9),
        ];
        for (name, [cmd, alt, shift], to, check) in cases {
            let mut g = Gesture::default();
            let mut down = pointer(press);
            (down.cmd, down.alt, down.shift) = (cmd, alt, shift);
            assert!(g.down(&down, &c).is_empty(), "{name}: press keeps the selection");
            assert!(matches!(g.state, State::Rotate { .. } | State::ModDrag { .. }), "{name}: no marquee");
            let mut mv = down;
            mv.at = to;
            assert!(matches!(g.moved(&mv, &c).as_slice(), [Outcome::Preview(_)]), "{name}");
            let up = g.up(&mv, &c);
            let [Outcome::Commit(nodes)] = up.as_slice() else { panic!("{name}: expected commit, got {up:?}") };
            assert!(nodes.len() == 1 && check(&nodes[0]), "{name}: {:?}", nodes[0]);
        }
        // ⌥ alone still pans with a selection.
        let mut g = Gesture::default();
        let mut alt = pointer(press);
        alt.alt = true;
        assert!(g.down(&alt, &c).is_empty());
        assert!(matches!(g.state, State::Pan { .. }));
    }

    #[test]
    fn modifier_press_with_locked_or_connector_selection_keeps_it_and_does_nothing() {
        let mut locked = node(Tool::Rectangle, "locked", 100., 100., true);
        locked.kind = Kind::Image;
        let mut free = node(Tool::Rectangle, "free", 700., 100., false);
        free.kind = Kind::Image;
        let mut line = node(Tool::Rectangle, "ln", 100., 500., false);
        line.kind = Kind::Connector;
        line.start_binding = Some(Default::default());
        let items = [&locked, &free, &line];
        for sel in [vec!["locked".to_string()], vec!["ln".to_string()]] {
            let c = ctx(&items, &sel, Tool::Select);
            // (cmd, alt, shift); empty canvas, and over the other unlocked item.
            for (cmd, alt, shift) in [(true, false, false), (true, true, false), (false, true, true), (true, true, true)] {
                for at in [[1500., 1500.], [750., 150.]] {
                    let mut g = Gesture::default();
                    let mut down = pointer(at);
                    (down.cmd, down.alt, down.shift) = (cmd, alt, shift);
                    assert!(g.down(&down, &c).is_empty(), "{sel:?} {down:?}: selection kept");
                    assert!(matches!(g.state, State::Idle), "{sel:?} {at:?}: no marquee/pan/transform");
                }
            }
        }
    }

    #[test]
    fn alt_modifier_drags_on_unselected_group_fill_or_interior_select_and_act_on_the_group() {
        let mut a = node(Tool::Rectangle, "a", 100., 100., false);
        let mut b = node(Tool::Rectangle, "b", 400., 100., false);
        for (n, x) in [(&mut a, 100.), (&mut b, 400.)] {
            (n.kind, n.x, n.width, n.height, n.group) = (Kind::Image, x, 100., 100., Some("g".into()));
        }
        let items = [&a, &b];
        let none: [String; 0] = [];
        let c = ctx(&items, &none, Tool::Select);
        // Gap between the members (empty group interior); ⌥⌘ scale, ⌥⇧ flip, ⌥⇧⌘ opacity.
        for (cmd, shift) in [(true, false), (false, true), (true, true)] {
            let mut g = Gesture::default();
            let mut down = pointer([300., 120.]);
            (down.cmd, down.alt, down.shift) = (cmd, true, shift);
            let out = g.down(&down, &c);
            assert_eq!(out, vec![Outcome::Select(vec!["a".into(), "b".into()])], "{cmd} {shift}");
            let State::ModDrag { originals, .. } = &g.state else { panic!("{cmd} {shift}: expected ModDrag") };
            assert_eq!(originals.len(), 2);
        }
    }

    #[test]
    fn held_c_and_shift_v_and_d_respect_locks_clamping_and_stationary_key_up() {
        let mut img = node(Tool::Rectangle, "img", 100., 100., false);
        img.kind = Kind::Image;
        img.width = 200.;
        img.height = 100.;
        img.crop = Some([0.2, 0.2, 0.6, 0.6]);
        let mut locked = img.clone();
        locked.id = "locked".into();
        locked.x = 500.;
        locked.locked = true;
        let items = [&img, &locked];
        let c = ctx(&items, &[], Tool::Select);

        // Held C outside crop_mode crops and clamps inside the existing [0.2..0.8] crop.
        let mut g = Gesture::default();
        let mut c_down = pointer([150., 125.]);
        c_down.held = Some('c');
        assert_eq!(g.down(&c_down, &c), vec![Outcome::Select(vec!["img".into()])]);
        let mut c_drag = c_down;
        c_drag.at = [400., 300.]; // past right/bottom edge of img [100..300, 100..200]
        assert!(matches!(g.moved(&c_drag, &c).as_slice(), [Outcome::CropOutline(Some(_))]));
        // Stationary HeldKeyUp('c') commits immediately and clears outline.
        let fin = g.finish_held_key('c', &c);
        assert_eq!(fin.len(), 2);
        assert_eq!(fin[0], Outcome::CropOutline(None));
        let Outcome::Commit(cropped) = &fin[1] else { panic!("expected crop commit") };
        let rect = cropped[0].crop.expect("cropped");
        assert!(rect[0] >= 0.2 - 1e-9 && rect[0] + rect[2] <= 0.8 + 1e-9, "clamped X: {rect:?}");
        assert!(rect[1] >= 0.2 - 1e-9 && rect[1] + rect[3] <= 0.8 + 1e-9, "clamped Y: {rect:?}");

        // Held ⇧V zooms inside crop and commits on stationary HeldKeyUp('v').
        let mut sv_down = pointer([200., 150.]);
        sv_down.held = Some('v');
        sv_down.shift = true;
        assert_eq!(g.down(&sv_down, &c), vec![Outcome::Select(vec!["img".into()])]);
        let mut sv_up = sv_down;
        sv_up.at = [200., 90.]; // upward drag magnifies (shrinks crop rect)
        assert!(matches!(g.moved(&sv_up, &c).as_slice(), [Outcome::Preview(n)] if n[0].crop.unwrap()[2] < 0.6));
        let sv_fin = g.finish_held_key('v', &c);
        assert!(matches!(sv_fin.as_slice(), [Outcome::Commit(n)] if n[0].crop.unwrap()[2] < 0.6));

        // Locked item starts nothing for C, ⇧V, or D.
        for (ch, shift) in [('c', false), ('v', true), ('d', false)] {
            let mut lp = pointer([550., 150.]);
            lp.held = Some(ch);
            lp.shift = shift;
            assert!(g.down(&lp, &c).is_empty());
            assert!(!g.active(), "locked item must not start held {ch}");
        }
    }

    #[test]
    fn modifier_and_crop_zoom_drags_ignore_release_tremor_and_reach_under_a_locked_overlay() {
        let mut img = node(Tool::Rectangle, "img", 100., 100., false);
        img.kind = Kind::Image;
        img.width = 200.;
        img.height = 100.;
        img.asset = Some("a".repeat(64));
        img.crop = Some([0.2, 0.2, 0.6, 0.6]);
        // A locked annotation on top of the image (last = topmost).
        let mut overlay = node(Tool::Rectangle, "note", 120., 120., true);
        overlay.width = 100.;
        overlay.height = 60.;
        let items = [&img, &overlay];
        let c = ctx(&items, &[], Tool::Select);
        let press = |alt, shift, cmd, held| {
            let mut p = pointer([150., 150.]);
            (p.alt, p.shift, p.cmd, p.held) = (alt, shift, cmd, held);
            p
        };
        // (⌥⇧⌘ opacity, ⌥⌘ scale, held ⇧V crop zoom): a 1 px tremor never commits.
        for (name, down) in [
            ("opacity", press(true, true, true, None)),
            ("scale", press(true, false, true, None)),
            ("crop zoom", press(false, true, false, Some('v'))),
        ] {
            let mut g = Gesture::default();
            assert_eq!(g.down(&down, &c), vec![Outcome::Select(vec!["img".into()])], "{name}: hits the image under the lock");
            assert!(g.active(), "{name} starts");
            assert!(!matches!(g.state, State::ModDrag { opacity_pct: Some(_), .. }), "{name}: no readout before the drag passes the slop");
            let mut tremor = down;
            tremor.at = [151., 150.];
            assert!(g.moved(&tremor, &c).is_empty(), "{name}: tremor shows no preview");
            assert!(g.up(&tremor, &c).is_empty(), "{name}: tremor commits nothing");
            // Without any move event the release still commits nothing.
            g.down(&down, &c);
            assert!(g.up(&tremor, &c).is_empty(), "{name}: release-only tremor commits nothing");
        }
        // Held ⇧V released by key after a tremor commits nothing either.
        let mut g = Gesture::default();
        let down = press(false, true, false, Some('v'));
        g.down(&down, &c);
        let mut tremor = down;
        tremor.at = [150., 151.];
        g.moved(&tremor, &c);
        assert!(g.finish_held_key('v', &c).is_empty());
        // Held C and D also reach the image under the locked overlay, like held V.
        for ch in ['c', 'd'] {
            let mut g = Gesture::default();
            g.down(&press(false, false, false, Some(ch)), &c);
            assert!(g.active(), "held {ch} starts on the unlocked image under the lock");
        }
    }

    #[test]
    fn shift_axis_locks_move_while_shift_space_moves_diagonally_under_space_pan_preset() {
        let rect = node(Tool::Rectangle, "a", 100., 100., false);
        let locked = node(Tool::Rectangle, "l", 450., 100., true);
        let items = [&rect, &locked];
        let sel = vec!["a".into()];
        let mut c = ctx(&items, &sel, Tool::Select);
        c.nav.preset = crate::nav::preset("miref"); // space_pan = true

        // ⇧ alone axis-locks move to dominant axis (horizontal here).
        let mut g = Gesture::default();
        assert!(g.down(&pointer([150., 150.]), &c).is_empty());
        let mut moved = pointer([210., 165.]);
        moved.shift = true;
        let out = g.moved(&moved, &c);
        let [Outcome::Preview(nodes)] = out.as_slice() else { panic!("expected preview") };
        assert!((nodes[0].x - 160.).abs() < 1e-6 && (nodes[0].y - 100.).abs() < 1e-6, "Y locked to 0");
        let commit = g.up(&moved, &c);
        let [Outcome::Commit(done)] = commit.as_slice() else { panic!("expected commit") };
        assert!((done[0].x - 160.).abs() < 1e-6 && (done[0].y - 100.).abs() < 1e-6);

        // ⇧+Space on already-selected unlocked item bypasses space_pan, keeps selection, moves freely in 2D.
        let mut ss_down = pointer([150., 150.]);
        ss_down.shift = true;
        ss_down.space = true;
        assert!(g.down(&ss_down, &c).is_empty(), "must not deselect already-selected item");
        assert!(g.is_moving());
        let mut ss_move = ss_down;
        ss_move.at = [210., 175.];
        let ss_out = g.moved(&ss_move, &c);
        let [Outcome::Preview(ss_nodes)] = ss_out.as_slice() else { panic!("expected 2D preview") };
        assert!((ss_nodes[0].x - 160.).abs() < 1e-6 && (ss_nodes[0].y - 125.).abs() < 1e-6, "free 2D move");
        g.cancel();

        // ⇧+Space on empty canvas or locked item still pans under space_pan preset.
        let mut ss_empty = ss_down;
        ss_empty.at = [10., 10.];
        assert!(g.down(&ss_empty, &c).is_empty());
        assert!(matches!(g.state, State::Pan { .. }));
        let mut ss_locked = ss_down;
        ss_locked.at = [500., 150.];
        assert!(g.down(&ss_locked, &c).is_empty());
        assert!(matches!(g.state, State::Pan { .. }));
    }
}

// ---- v2 entry points (stubs from `v2-contracts`; docs/plans/2026-12-02-v2.md §2.1). The owning Wave 2/3 task fills them in. ----

/// Screen pixels one full SpaceMouse push pans per report.
const SPACE_MOUSE_PAN_PX: f64 = 24.;
/// Zoom factor exponent per full push/pull of the cap.
const SPACE_MOUSE_ZOOM: f64 = 0.05;

/// `Event::SpaceMouse`: pan with the cap's x/y and zoom about the view centre with its z (push in =
/// zoom in). Rotation axes are ignored (the canvas camera does not rotate); a locked canvas stays put.
pub fn on_space_mouse(core: &mut crate::Core, translate: [f64; 3], _rotate: [f64; 3]) -> Vec<crate::Effect> {
    if core.board.is_none() || crate::modes::camera_locked(core) || !translate.iter().all(|v| v.is_finite()) {
        return Vec::new();
    }
    let [dx, dy, dz] = translate.map(|v| v.clamp(-1., 1.));
    let cam = core.camera;
    let mut next = Camera { x: cam.x - dx * SPACE_MOUSE_PAN_PX, y: cam.y - dy * SPACE_MOUSE_PAN_PX, ..cam };
    if dz != 0. {
        let v = core.viewport;
        next = next.zoom_at([v[0] + v[2] / 2., v[1] + v[3] / 2.], next.zoom * (-dz * SPACE_MOUSE_ZOOM).exp());
    }
    if next == cam {
        return Vec::new();
    }
    core.set_camera(next);
    vec![crate::Effect::View]
}

/// `Event::ScreenPixel`: a colour sampled outside the window answers a held-`S` probe (#43). Its
/// alpha is dropped: the readout ignores opacity, like PureRef's picker.
pub fn on_screen_pixel(core: &mut crate::Core, rgba: [u8; 4]) -> Vec<crate::Effect> {
    let rgb = [rgba[0], rgba[1], rgba[2]];
    if core.eyedropper_mode == 3 && core.color_probe_commit_pending {
        core.color_probe_commit_pending = false;
        core.eyedropper_mode = 0;
        core.eyedropper_at = None;
        core.color_probe = None;
        core.color_probe_at = None;
        return core.copy_sampled_color(rgb);
    }
    if !matches!(core.gesture.state, State::ColorProbe { .. }) {
        return Vec::new();
    }
    let Some(at) = core.color_probe_at.or(core.color_probe.map(|(_, at)| at)) else { return Vec::new() };
    let probe = Some((rgb, at));
    if core.color_probe == probe {
        return Vec::new();
    }
    core.color_probe = probe;
    vec![crate::Effect::View]
}

/// Held-`S` readout (#43): hex, RGB and HSV of the picked colour (opacity ignored).
pub fn color_hud_text(rgb: [u8; 3]) -> String {
    let [r, g, b] = rgb;
    let [h, s, v] = rgb_to_hsv(rgb);
    format!("#{r:02X}{g:02X}{b:02X}  RGB {r}, {g}, {b}  HSV {h}°, {s}%, {v}%")
}

/// RGB to HSV, rounded to whole degrees and percent.
fn rgb_to_hsv([r, g, b]: [u8; 3]) -> [u32; 3] {
    let [r, g, b] = [r, g, b].map(|c| f64::from(c) / 255.);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0. {
        0.
    } else if max == r {
        60. * ((g - b) / d).rem_euclid(6.)
    } else if max == g {
        60. * ((b - r) / d + 2.)
    } else {
        60. * ((r - g) / d + 4.)
    };
    let s = if max == 0. { 0. } else { d / max };
    [(h.round() as u32) % 360, (s * 100.).round() as u32, (max * 100.).round() as u32]
}

/// Held-`D` readout (#44): name, source pixels, on-board size, scale, rotation, flips, crop, and the
/// source pixel under the pointer.
pub fn image_info_text(item: &Node, source: Option<(f64, f64)>, pixel: Option<[u64; 2]>) -> String {
    let mut lines = Vec::new();
    if !item.name.is_empty() {
        lines.push(item.name.clone());
    }
    if let Some((sw, sh)) = source {
        let crop = item.crop.unwrap_or([0., 0., 1., 1.]);
        let (cw, ch) = ((sw * crop[2]).round(), (sh * crop[3]).round());
        lines.push(format!("{} × {} px", sw.round(), sh.round()));
        if item.crop.is_some() {
            lines.push(format!("Crop {cw} × {ch} px"));
        }
        if cw > 0. {
            lines.push(format!("Scale {:.0} %", item.width / cw * 100.));
        }
    }
    lines.push(format!("Size {:.0} × {:.0}", item.width, item.height));
    if item.rotation.rem_euclid(360.) != 0. {
        lines.push(format!("Rotation {:.1}°", item.rotation.rem_euclid(360.)));
    }
    match (item.flip_x, item.flip_y) {
        (true, true) => lines.push("Flipped H + V".into()),
        (true, false) => lines.push("Flipped H".into()),
        (false, true) => lines.push("Flipped V".into()),
        _ => {}
    }
    if item.opacity < 1. {
        lines.push(format!("Opacity {:.0} %", item.opacity * 100.));
    }
    if let Some([x, y]) = pixel {
        lines.push(format!("Pixel {x}, {y}"));
    }
    lines.join("\n")
}

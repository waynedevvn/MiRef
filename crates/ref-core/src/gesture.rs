//! Pure pointer and wheel gesture state machine ported from Studio's scene.
use crate::camera::Camera;
use crate::nav::Act;
use crate::resize;
use crate::select::{self, Handle, Marquee, RotateEdge};
use crate::tool::{DrawMode, SelectMode, Tool};
use crate::transform;
use ref_editor::{CropShape, Group, Kind, Node};
use std::collections::BTreeMap;

/// Mouse button associated with a pointer event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    /// Primary button.
    Left,
    /// Middle wheel button.
    Middle,
    /// Secondary button.
    Right,
    /// Back/forward or other extra button (pen barrel buttons often arrive as these).
    Aux,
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
    /// Normalized pen pressure, with 0.5 used when the shell has no pressure reading.
    pub pressure: Option<f32>,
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
    /// Board group hierarchy map (group ID -> name and optional parent).
    pub groups: &'a BTreeMap<String, Group>,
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
    /// Active board marquee mode.
    pub select_mode: SelectMode,
    /// Shape to draw while in image crop mode.
    pub crop_shape: CropShape,
    /// Remembered per-tool style defaults keyed by tool slot.
    pub tool_defaults: &'a BTreeMap<String, crate::tool::ToolStyleDefaults>,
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
    /// Place a new item at the given world coordinates.
    Place([f64; 2]),
    /// Ask the core to sample a colour under the screen pointer.
    /// The second field is the mode: 0 copy only, 1 (Shift) drop a chip, 2 (Alt) recolour selection or drop a swatch.
    PickPixel([f64; 2], u8),
    /// Open the context menu at the given screen coordinates (emitted by E2 on touch hold-then-release).
    ContextMenu([f64; 2]),
    /// Show the one-time hint when pressing on empty canvas with the Connector tool.
    ConnectorHint,
}

/// Screen-pixel movement threshold distinguishing a coarse touch tap or hold-lift from a drag.
const TOUCH_DRAG_PX: f64 = 4.0;
/// Mouse travel (screen px) before a press on an item becomes a move. A click that jitters a pixel
/// used to start a move: the bars hid, the dock dimmed and the X/Y readout showed for a few frames
/// (a flash on every selection change, 26/11), and the release committed a 1 px nudge.
const MOUSE_DRAG_PX: f64 = 3.0;
/// Cubic subdivision can produce up to four points per sampled span.
const MAX_POINTER_SAMPLES: usize = 4096;

/// What a coarse-pointer tap (release without dragging) selects or clears.
pub(crate) enum TapTarget {
    Empty,
    Item { id: String, group_ids: Vec<String> },
}

pub(crate) enum TransformTarget {
    Item(Node),
    Group { frame: Node, members: Vec<Node> },
}

impl TransformTarget {
    pub(crate) fn frame(&self) -> &Node {
        match self {
            Self::Item(item) => item,
            Self::Group { frame, .. } => frame,
        }
    }

    fn resize(&self, handle: Handle, start: [f64; 2], end: [f64; 2], shift: bool) -> Vec<Node> {
        match self {
            Self::Item(item) => vec![resize::resize(item, handle, start, end, shift)],
            Self::Group { frame, members } => resize::resize_group(frame, members, handle, start, end),
        }
    }

    fn rotate(&self, rotation: f64) -> Vec<Node> {
        match self {
            Self::Item(item) => {
                let mut next = item.clone();
                next.rotation = rotation;
                vec![next]
            }
            Self::Group { frame, members } => {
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
    },
    Crop { original: Node, edge: usize, start: [f64; 2], had_preview: bool },
    /// The source follows the drag behind a fixed crop window.
    CropPan { original: Node, start: [f64; 2], had_preview: bool },
    /// `line`: Shift was held while drawing, so the stroke is a straight start-to-end line.
    Create { tool: Tool, points: Vec<[f64; 2]>, pressures: Vec<f32>, line: bool },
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
    },
    Marquee {
        start_screen: [f64; 2],
        held_at: Option<[f64; 2]>,
        dragged: bool,
        mode: SelectMode,
        points: Vec<[f64; 2]>,
    },
}

/// Transient preview ID used while dragging a freehand drawing or connector before commit.
pub(crate) const PREVIEW_CREATE_ID: &str = "__preview_create";

/// Stateful pointer gesture recognizer for pan, move, resize, and marquee.
#[derive(Default)]
pub struct Gesture {
    pub(crate) state: State,
    active_button: Option<Button>,
    group_click: Option<(String, [f64; 2])>,
}

impl Gesture {
    /// Start a gesture or emit an immediate click outcome on pointer press.
    pub fn down(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        let mut outcomes = match &self.state {
            State::Marquee { mode, .. } => vec![clear_marquee(*mode)],
            State::CropRegion { .. } => vec![Outcome::CropOutline(None)],
            _ => Vec::new(),
        };
        outcomes.extend(self.down_inner(p, ctx));
        self.active_button = self.active().then_some(p.button);
        outcomes
    }

    fn down_inner(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        let last_group_click = self.group_click.take().filter(|_| self.active_button.is_none());
        self.state = State::Idle;
        self.active_button = None;
        let act = ctx.nav.preset.act(p.button, crate::nav::mods(p.shift, p.alt, p.ctrl, p.cmd));
        let act = if p.button == Button::Left && (ctx.tool == Tool::Hand || p.space) { Some(Act::Pan) } else { act };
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
                let (next_selection, outcomes) = select_for_press(item, p.shift, ctx);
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
                    None => State::Idle,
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
        if ctx.tool == Tool::Draw || (ctx.tool == Tool::Rectangle && ctx.shape_tool.is_line()) {
            let line = p.shift || (ctx.tool == Tool::Rectangle && ctx.shape_tool.is_line());
            self.state = State::Create {
                tool: ctx.tool,
                points: vec![world],
                pressures: vec![p.pressure()],
                line,
            };
            return Vec::new();
        }
        if ctx.tool != Tool::Select {
            return vec![Outcome::Place(world)];
        }
        if !ctx.crop_mode && !ctx.editing_text && p.button == Button::Left && p.alt && !p.cmd && !p.ctrl {
            if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
                let item = ctx.items[idx];
                if !item.locked && transform::crop_capable(item) && item.crop.is_some() {
                    let mut outcomes = Vec::new();
                    if ctx.selection != [item.id.as_str()] {
                        outcomes.push(Outcome::Select(vec![item.id.clone()]));
                    }
                    self.state = State::CropPan { original: item.clone(), start: world, had_preview: false };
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
        let slop = if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX };
        let double_click = |item: &Node| {
            // The platform counts nearby presses, including presses on other canvas targets.
            // Enter a grouped item only after a completed click on that same item near the same point.
            let same_group_member = last_group_click
                .as_ref()
                .is_some_and(|(id, start)| id == &item.id && screen_dist(p.at, *start) <= slop)
                && ctx.selection.contains(&item.id);
            if p.clicks >= 2 && !p.shift && !item.locked && (item.group.is_none() || same_group_member) {
                double_click_outcome(item)
            } else {
                None
            }
        };
        if !ctx.crop_mode && !ctx.editing_text
            && let Some(item) = hit
            && ctx.coarse
            && let Some(outcome) = double_click(item)
        {
            return vec![outcome];
        }
        if ctx.selection.len() == 1 {
            if let Some(item) = ctx.items.iter().copied().find(|i| i.id == ctx.selection[0] && !i.locked) {
                if ctx.crop_mode {
                    if transform::crop_capable(item) {
                        if ctx.crop_shape != CropShape::Rect || item.crop_shape != CropShape::Rect {
                            if let Some(uv) = transform::crop_start_uv(item, world, ctx.camera.zoom) {
                                self.state = if p.alt && item.crop.is_some() {
                                    State::CropPan { original: item.clone(), start: world, had_preview: false }
                                } else {
                                    State::CropRegion {
                                        original: item.clone(),
                                        shape: ctx.crop_shape,
                                        start_screen: p.at,
                                        points: vec![uv],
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
                            self.state = State::CropPan { original: item.clone(), start: world, had_preview: false };
                            return Vec::new();
                        }
                    }
                } else if !ctx.editing_text {
                    let metrics = select::handle_metrics(ctx.coarse);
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
                    match handle_hit_at(item, &ctx.camera, p.at, metrics) {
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
            && let Some(members) = crate::doc::selected_group(
                ctx.groups, ctx.items, ctx.unshown_group_members, ctx.selection,
            )
        {
            let mut frame = transform::group_frame(members.iter().copied());
            frame.locked |= ctx.unshown_group_members.iter().any(|item| item.locked);
            let metrics = select::handle_metrics(ctx.coarse);
            let handle = select::handle_at_with(&frame, &ctx.camera, p.at, metrics);
            let edge = select::rotate_zone_at_with(&frame, &ctx.camera, p.at, metrics);
            if handle.is_some() || edge.is_some() {
                let members = members.into_iter()
                    .chain(ctx.unshown_group_members.iter().copied())
                    .cloned()
                    .collect();
                let target = TransformTarget::Group { frame, members };
                self.state = match (handle, edge) {
                    (Some(handle), _) => State::Resize { target, handle, start: world, had_preview: false },
                    (None, Some(edge)) => rotate_state(target, edge, world, p.at),
                    _ => unreachable!(),
                };
                return Vec::new();
            }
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
                    let originals = unlocked_originals(ctx.selection, ctx);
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
                let group_ids = group_ids_for(item, ctx);
                self.state = State::Pan {
                    start: p.at,
                    camera: ctx.camera,
                    coarse_tap: Some(TapTarget::Item { id: item.id.clone(), group_ids }),
                    dragged: false,
                };
                return Vec::new();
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
                let (next_selection, outcomes) = select_for_press(item, p.shift, ctx);
                if !next_selection.is_empty() {
                    self.state = State::DragCopyOnly {
                        start_screen: p.at,
                        dragged: false,
                    };
                }
                return outcomes;
            }
            if let Some(outcome) = double_click(item) {
                return vec![outcome];
            }
            if !p.shift && item.group.is_some() {
                self.group_click = Some((item.id.clone(), p.at));
            }
            let (next_selection, outcomes) = select_for_press(item, p.shift, ctx);
            let originals = unlocked_originals(&next_selection, ctx);
            if !originals.is_empty() {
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
        let mut outcomes = Vec::new();
        if !p.shift && !ctx.selection.is_empty() {
            outcomes.push(Outcome::Select(Vec::new()));
        }
        self.state = State::Marquee {
            start_screen: p.at,
            held_at: None,
            dragged: true,
            mode: ctx.select_mode,
            points: vec![world],
        };
        outcomes
    }

    /// Update an active gesture as the pointer moves.
    pub fn moved(&mut self, p: &Pointer, ctx: &Ctx) -> Vec<Outcome> {
        self.clear_dragged_group_click(p, ctx);
        let world = ctx.camera.to_world(p.at);
        match &mut self.state {
            State::Idle => Vec::new(),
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
                let dx = world[0] - start[0];
                let dy = world[1] - start[1];
                if dx == 0. && dy == 0. && !*had_preview {
                    return Vec::new();
                }
                *had_preview = true;
                *held_at = None;
                vec![Outcome::Preview(shifted(originals, dx, dy))]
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
                vec![Outcome::Preview(target.resize(*handle, *start, world, p.shift))]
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
            State::Rotate { target, start_angle, rotation, pointer, had_preview, .. } => {
                *rotation = drag_rotation(target.frame(), *start_angle, world, p.shift);
                *pointer = p.at;
                *had_preview = true;
                vec![Outcome::Preview(target.rotate(*rotation))]
            }
            State::Crop { original, edge, start, had_preview } => {
                *had_preview = true;
                let next = transform::crop_drag(original, *edge, [world[0]-start[0], world[1]-start[1]]);
                vec![Outcome::Preview(vec![next])]
            }
            State::CropPan { original, start, had_preview } => {
                if world == *start && !*had_preview {
                    return Vec::new();
                }
                *had_preview = true;
                let next = transform::crop_pan(original, [world[0] - start[0], world[1] - start[1]]);
                vec![Outcome::Preview(vec![next])]
            }
            State::Create { tool, points, pressures, line } => {
                *line |= p.shift;
                sample_stroke(points, pressures, world, p.pressure(), *line);
                vec![Outcome::Preview(vec![build_create_node(*tool, points, ctx, true)])]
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
            State::CropRegion { original, shape, start_screen, points } => {
                if screen_dist(p.at, *start_screen) <= TOUCH_DRAG_PX && points.len() == 1 {
                    return Vec::new();
                }
                sample_crop(points, original, *shape, world);
                vec![Outcome::CropOutline(transform::crop_outline(original, *shape, points))]
            }
            State::Marquee { start_screen, held_at, dragged, mode, points } => {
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
                vec![outline]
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
        match std::mem::take(&mut self.state) {
            State::Pan { start, coarse_tap: Some(target), dragged: false, .. }
                if screen_dist(p.at, start) <= TOUCH_DRAG_PX =>
            {
                resolve_tap(target, p, ctx)
            }
            State::Idle | State::Pan { .. } | State::Zoom { .. } | State::DragCopyOnly { .. } => Vec::new(),
            State::Move { start, start_screen, originals, had_preview, coarse, held_at } => {
                if let Some(at) = held_at && !had_preview && screen_dist(p.at, start_screen) <= TOUCH_DRAG_PX {
                    return vec![Outcome::ContextMenu(at)];
                }
                if !had_preview && screen_dist(p.at, start_screen) <= if coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX } {
                    return Vec::new();
                }
                let dx = world[0] - start[0];
                let dy = world[1] - start[1];
                if dx == 0. && dy == 0. {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(shifted(&originals, dx, dy))]
            }
            State::Resize { target, handle, start, had_preview } => {
                if world == start {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let next = target.resize(handle, start, world, p.shift);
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
            State::Rotate { target, start_angle, had_preview, .. } => {
                let frame = target.frame();
                let angle = angle_to(frame, world);
                if !had_preview && angle == start_angle { return Vec::new(); }
                let next = target.rotate(drag_rotation(frame, start_angle, world, p.shift));
                if matches!(target, TransformTarget::Group { .. }) && next == target.originals() {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(next)]
            }
            State::Crop { original, edge, start, had_preview } => {
                if !had_preview { return Vec::new(); }
                vec![Outcome::Commit(vec![transform::crop_drag(&original, edge, [world[0]-start[0], world[1]-start[1]])])]
            }
            State::CropPan { original, start, had_preview } => {
                if world == start {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                let next = transform::crop_pan(&original, [world[0] - start[0], world[1] - start[1]]);
                if next == original {
                    return if had_preview { vec![Outcome::Preview(Vec::new())] } else { Vec::new() };
                }
                vec![Outcome::Commit(vec![next])]
            }
            State::Create { tool, mut points, mut pressures, line } => {
                let line = line || p.shift;
                // Pointer Events report zero pressure after the pointer is released.
                let pressure = if p.pressure == Some(0.0) {
                    pressures.last().copied().unwrap_or_else(|| p.pressure())
                } else {
                    p.pressure()
                };
                sample_stroke(&mut points, &mut pressures, world, pressure, line);
                let node = if tool == Tool::Draw && !line {
                    finish_freehand(&points, &pressures, ctx)
                } else {
                    build_create_node(tool, &points, ctx, false)
                };
                vec![Outcome::Commit(vec![node])]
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
            State::CropRegion { original, shape, start_screen, mut points } => {
                let mut outcomes = vec![Outcome::CropOutline(None)];
                if ctx.crop_mode && ctx.selection == [original.id.as_str()]
                    && !ctx.read_only && (points.len() > 1 || screen_dist(p.at, start_screen) > TOUCH_DRAG_PX)
                    && let Some(&current) = ctx.items.iter().find(|i| i.id == original.id && !i.locked && transform::crop_capable(i))
                {
                    sample_crop(&mut points, &original, shape, world);
                    if let Some(next) = transform::crop_region(current, shape, &points)
                        && next != *current
                    {
                        outcomes.push(Outcome::Commit(vec![next]));
                    }
                }
                outcomes
            }
            State::Marquee { start_screen, held_at, dragged, mode, mut points } => {
                if let Some(at) = held_at && !dragged && screen_dist(p.at, start_screen) <= TOUCH_DRAG_PX {
                    return vec![Outcome::ContextMenu(at)];
                }
                let mut outcomes = vec![clear_marquee(mode)];
                sample_contour(&mut points, world, mode != SelectMode::Lasso);
                let rect = select::contour_bounds(&points).expect("marquee has a start point");
                if rect[2] * ctx.camera.zoom > TOUCH_DRAG_PX || rect[3] * ctx.camera.zoom > TOUCH_DRAG_PX {
                    let hits = match mode {
                        SelectMode::Rect | SelectMode::SmartLasso => select::in_rect(ctx.items, rect),
                        SelectMode::Ellipse => {
                            let (center, radii) = ellipse_from_rect(rect);
                            select::items_in_ellipse(ctx.items, center, radii)
                        }
                        SelectMode::Lasso => select::items_in_lasso(ctx.items, &points),
                    };
                    let mut ids = if p.shift { ctx.selection.to_vec() } else { Vec::new() };
                    for idx in hits {
                        let id = &ctx.items[idx].id;
                        if !ids.iter().any(|existing| existing == id) {
                            ids.push(id.clone());
                        }
                    }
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
        if let Some(idx) = select::hit_at(ctx.items, world, ctx.camera.zoom) {
            let item = ctx.items[idx];
            let mut outcomes = Vec::new();
            let next_selection = if ctx.selection.iter().any(|id| id == &item.id) {
                ctx.selection.to_vec()
            } else {
                let group_ids = group_ids_for(item, ctx);
                outcomes.push(Outcome::Select(group_ids.clone()));
                group_ids
            };
            let originals = unlocked_originals(&next_selection, ctx);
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
        };
        Vec::new()
    }

    /// Abort the active gesture and drop any live preview or marquee.
    pub fn cancel(&mut self) -> Vec<Outcome> {
        self.active_button = None;
        self.group_click = None;
        match std::mem::take(&mut self.state) {
            State::Idle | State::DragCopyOnly { .. } => Vec::new(),
            State::Pan { .. } | State::Zoom { .. } | State::Move { .. } | State::Resize { .. }
            | State::ParamHandle { .. } | State::Rotate { .. } | State::Crop { .. } | State::CropPan { .. }
            | State::Create { .. } | State::Connect { .. } | State::Reconnect { .. } => {
                vec![Outcome::Preview(Vec::new())]
            }
            State::Marquee { mode, .. } => vec![clear_marquee(mode), Outcome::Preview(Vec::new())],
            State::CropRegion { .. } => vec![Outcome::CropOutline(None)],
        }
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

    pub(crate) fn clear_group_click(&mut self) {
        self.group_click = None;
    }

    fn clear_dragged_group_click(&mut self, p: &Pointer, ctx: &Ctx) {
        let slop = if ctx.coarse { TOUCH_DRAG_PX } else { MOUSE_DRAG_PX };
        if self.active_button.is_some()
            && self.group_click.as_ref().is_some_and(|(_, start)| screen_dist(p.at, *start) > slop)
        {
            self.group_click = None;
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

fn rotate_state(target: TransformTarget, edge: RotateEdge, world: [f64; 2], pointer: [f64; 2]) -> State {
    State::Rotate {
        start_angle: angle_to(target.frame(), world),
        rotation: target.frame().rotation,
        target,
        edge,
        pointer,
        had_preview: false,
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

fn sample_stroke(
    points: &mut Vec<[f64; 2]>,
    pressures: &mut Vec<f32>,
    point: [f64; 2],
    pressure: f32,
    line: bool,
) {
    if !line && points.last() == Some(&point) {
        return;
    }
    if !line && points.len() == MAX_POINTER_SAMPLES {
        thin_samples(pressures);
    }
    sample_contour(points, point, line);
    pressures.truncate(points.len() - 1);
    pressures.push(pressure);
}

fn finish_freehand(points: &[[f64; 2]], pressures: &[f32], ctx: &Ctx) -> Node {
    if ctx.draw_mode == DrawMode::Sketch
        && let Some(shape) = crate::sketch::recognize_at_zoom(points, ctx.camera.zoom)
    {
        let mut node = build_create_node(Tool::Draw, points, ctx, false);
        crate::edit::apply_recognized_shape(&mut node, shape);
        if node.kind != Kind::Path
            && let Some(fill) = ctx.tool_defaults.get(DrawMode::Sketch.slot()).and_then(|d| d.fill_color.as_ref())
        {
            node.fill.clone_from(fill);
        }
        return node;
    }
    let pressures = if ctx.draw_mode == DrawMode::Pen {
        let count = pressures.len() as f32;
        let mean = pressures.iter().sum::<f32>() / count;
        let variance = pressures.iter().map(|p| (p - mean).powi(2)).sum::<f32>() / count;
        // A 5% standard deviation preserves light tapers while ignoring minor sensor noise.
        (variance > 0.05_f32.powi(2)).then(|| {
            pressures.iter().map(|p| (p.clamp(0.05, 1.0) * 255.0).round() as u8).collect::<Vec<_>>()
        })
    } else {
        None
    };
    let (smoothed, pressures) = crate::sketch::smooth_freehand(points, pressures.as_deref(), ctx.camera.zoom);
    let mut node = build_create_node(Tool::Draw, if smoothed.len() < 2 { points } else { &smoothed }, ctx, false);
    node.pressures = pressures.filter(|samples| samples.windows(2).any(|pair| pair[0] != pair[1]));
    if node.pressures.is_some() {
        node.start_head = None;
        node.end_head = None;
    }
    node
}

fn sample_crop(points: &mut Vec<[f64; 2]>, item: &Node, shape: CropShape, world: [f64; 2]) {
    let uv = transform::crop_uv(item, world).map(|v| v.clamp(0.0, 1.0));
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

fn build_create_node(tool: Tool, points: &[[f64; 2]], ctx: &Ctx, preview: bool) -> Node {
    let start_world = points.first().copied().unwrap_or([0.0, 0.0]);
    let end_world = points.last().copied().unwrap_or(start_world);
    let is_shape_line = tool == Tool::Rectangle && ctx.shape_tool.is_line();
    let max_z = ctx.items.iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.0);

    if is_shape_line {
        let mut node = crate::tool::place(Tool::Draw, [0.0, 0.0], ctx.camera.zoom, 0)
            .unwrap_or_else(|| panic!("tool template"));
        if preview {
            node.id = PREVIEW_CREATE_ID.into();
        }
        node.z = max_z + 1.0;
        let dist = screen_dist(ctx.camera.to_screen(start_world), ctx.camera.to_screen(end_world));
        if !preview && dist < 4.0 {
            let scale = crate::tool::spawn_scale(ctx.camera.zoom);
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
        crate::tool::stamp_defaults(&mut node, tool, ctx.shape_tool, ctx.draw_mode, ctx.camera.zoom, ctx.tool_defaults);
        return node;
    }

    let (min_x, min_y, max_x, max_y, raw_points): (f64, f64, f64, f64, Vec<[f64; 2]>) =
        if tool == Tool::Connector {
            (
                start_world[0].min(end_world[0]),
                start_world[1].min(end_world[1]),
                start_world[0].max(end_world[0]),
                start_world[1].max(end_world[1]),
                vec![start_world, end_world],
            )
        } else {
            let min_x = points.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let min_y = points.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let max_x = points.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
            let max_y = points.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
            (min_x, min_y, max_x, max_y, points.to_vec())
        };
    let mut node = crate::tool::place(tool, [0.0, 0.0], ctx.camera.zoom, 0)
        .unwrap_or_else(|| panic!("tool template"));
    if preview {
        node.id = PREVIEW_CREATE_ID.into();
    }
    node.z = max_z + 1.0;
    node.x = min_x;
    node.y = min_y;
    node.width = (max_x - min_x).max(1.0);
    node.height = (max_y - min_y).max(1.0);
    node.points = raw_points.into_iter().map(|p| [p[0] - min_x, p[1] - min_y]).collect();
    if tool == Tool::Draw {
        if node.points.len() == 1 {
            node.points.push(node.points[0]);
        }
        if !ctx.pen_color.is_empty() {
            node.stroke = ctx.pen_color.to_owned();
        }
        if ctx.draw_mode == DrawMode::Pen && ctx.pen_width.is_finite() && ctx.pen_width > 0.0 {
            node.stroke_width = (ctx.pen_width * crate::tool::spawn_scale(ctx.camera.zoom)).clamp(0.5, 4096.0);
        }
    }
    if tool == Tool::Connector {
        node.start_binding = select::hit_at(ctx.items, start_world, ctx.camera.zoom)
            .map(|index| ctx.items[index].id.clone());
        node.end_binding = select::hit_at(ctx.items, end_world, ctx.camera.zoom)
            .map(|index| ctx.items[index].id.clone());
    }
    crate::tool::stamp_defaults(&mut node, tool, ctx.shape_tool, ctx.draw_mode, ctx.camera.zoom, ctx.tool_defaults);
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
) -> Option<HandleHit> {
    let param = param_handle_at_dist(item, camera, screen, metrics);
    let resize = select::handle_at_with_dist(item, camera, screen, metrics);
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

fn marquee_rect(a: [f64; 2], b: [f64; 2]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), (b[0] - a[0]).abs(), (b[1] - a[1]).abs()]
}

fn screen_dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn double_click_outcome(item: &Node) -> Option<Outcome> {
    match item.kind {
        Kind::Text | Kind::Note | Kind::Table | Kind::Rectangle | Kind::Ellipse => {
            Some(Outcome::BeginEdit(item.id.clone()))
        }
        Kind::Gif | Kind::Video | Kind::Embed => Some(Outcome::OpenPlayer(item.id.clone())),
        _ => None,
    }
}

fn group_ids_for(item: &Node, ctx: &Ctx) -> Vec<String> {
    if let Some(g) = item.group.as_deref() {
        let root = crate::doc::outermost_group_id(ctx.groups, g);
        let mut members: Vec<String> = ctx
            .items
            .iter()
            .copied()
            .filter(|i| {
                i.group
                    .as_deref()
                    .is_some_and(|ig| crate::doc::outermost_group_id(ctx.groups, ig) == root)
            })
            .map(|i| i.id.clone())
            .collect();
        if !members.contains(&item.id) {
            members.push(item.id.clone());
        }
        members
    } else {
        vec![item.id.clone()]
    }
}

fn select_for_press(item: &Node, shift: bool, ctx: &Ctx) -> (Vec<String>, Vec<Outcome>) {
    let mut outcomes = Vec::new();
    let group_ids = group_ids_for(item, ctx);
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

fn unlocked_originals(selection: &[String], ctx: &Ctx) -> Vec<Node> {
    ctx.items
        .iter()
        .copied()
        .filter(|i| {
            !i.locked
                && selection.iter().any(|id| id == &i.id)
                && !(i.kind == Kind::Connector && (i.start_binding.is_some() || i.end_binding.is_some()))
        })
        .cloned()
        .collect()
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
            space: false,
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
            groups: EMPTY.get_or_init(BTreeMap::new),
            selection,
            camera: Camera::default(),
            tool,
            shape_tool: crate::tool::ShapeTool::default(),
            tool_defaults: EMPTY_DEFAULTS.get_or_init(BTreeMap::new),
            canvas_locked: false,
            crop_mode: false,
            crop_shape: CropShape::Rect,
            draw_mode: DrawMode::Pen,
            select_mode: SelectMode::Rect,
            editing_text: false,
            pen_color: crate::theme::ACCENT_DEFAULT_HEX,
            pen_width: 3.0,
            nav: Default::default(),
            read_only: false,
            drag_copy: false,
            coarse: false,
        }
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
        assert_eq!(g.moved(&pointer([380., 300.]), &c), vec![Outcome::Marquee(Some([50., 50., 330., 250.]))]);
        assert_eq!(
            g.up(&pointer([380., 300.]), &c),
            vec![Outcome::Marquee(None), Outcome::Select(vec!["in".into()])],
        );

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
        let c = ctx(&items, &[], Tool::Select);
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
        let at = |x, y, button, alt| Pointer { at: [x, y], button, shift: false, alt, cmd: false, ctrl: false, clicks: 1, space: false, pressure: None };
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
    fn alt_drag_outside_crop_mode_pans_cropped_image_and_skips_uncropped() {
        let mut cropped = node(Tool::Rectangle, "cropped", 100., 100., false);
        cropped.kind = Kind::Image;
        cropped.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let mut uncropped = node(Tool::Rectangle, "full", 400., 100., false);
        uncropped.kind = Kind::Image;
        let items = [&cropped, &uncropped];
        let c = ctx(&items, &[], Tool::Select);
        let mut g = Gesture::default();

        // Alt+drag on unselected cropped image selects it and pans its crop in one commit.
        let mut down = pointer([220., 180.]);
        down.alt = true;
        assert_eq!(g.down(&down, &c), vec![Outcome::Select(vec!["cropped".into()])]);
        let mut moved = pointer([268., 180.]);
        moved.alt = true;
        assert!(matches!(g.moved(&moved, &c).as_slice(), [Outcome::Preview(n)] if (n[0].x, n[0].y) == (100., 100.)));
        let up = g.up(&moved, &c);
        let [Outcome::Commit(nodes)] = up.as_slice() else { panic!("expected crop-pan commit") };
        assert_eq!((nodes[0].x, nodes[0].y, nodes[0].width, nodes[0].height), (100., 100., 240., 160.));
        assert!((nodes[0].crop.unwrap()[0] - 0.15).abs() < 1e-9);

        // Alt+drag on an uncropped image outside crop mode falls through to normal Move.
        let mut down_full = pointer([450., 150.]);
        down_full.alt = true;
        assert_eq!(g.down(&down_full, &c), vec![Outcome::Select(vec!["full".into()])]);
        assert!(g.is_moving());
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

        // Clicking without dragging (dist < 4.0) with ShapeTool::Arrow places a default 200x1 arrow path.
        let mut c_arrow = ctx(&items, &[], Tool::Rectangle);
        c_arrow.shape_tool = crate::tool::ShapeTool::Arrow;
        assert!(g.down(&pointer([300., 200.]), &c_arrow).is_empty());
        let up_click = g.up(&pointer([302., 201.]), &c_arrow);
        let [Outcome::Commit(anodes)] = up_click.as_slice() else { panic!("expected arrow commit") };
        assert_eq!(anodes[0].kind, Kind::Path);
        assert_eq!((anodes[0].width, anodes[0].height), (200., 1.));
        assert_eq!(anodes[0].points, vec![[0., 0.], [200., 0.]]);
        assert_eq!(anodes[0].end_head, Some(ref_editor::LineEnd::Arrow));
        assert_eq!(anodes[0].start_binding, None);
        assert_eq!(anodes[0].end_binding, None);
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
        assert!(handle_hit_at(&tiny, &c_tiny.camera, [116., 115.], select::handle_metrics(true)).is_none());
    }
}

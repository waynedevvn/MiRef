//! Presentation data for the approved board-working drag state.
use crate::{Core, arrange, gesture::State, settings::Value, theme};

/// Screen-space snap threshold for smart alignment guides in pixels.
pub const SMART_GUIDE_THRESHOLD_PX: f64 = 6.0;

/// A world-space alignment guide segment connecting snapped edges during a drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuideSegment {
    /// World-space start point `[x, y]`.
    pub from: [f64; 2],
    /// World-space end point `[x, y]`.
    pub to: [f64; 2],
}

/// Screen geometry and exact demo copy while moving artwork.
pub struct DragView {
    /// Original rotated screen bounds of each moved item, including path ink.
    pub ghosts: Vec<[f64; 4]>,
    /// Current moved union in screen coordinates, including path ink.
    pub active: [f64; 4],
    /// Screen left/top snap guides when snapping is enabled.
    pub guides: Option<[f64; 2]>,
    /// Active smart-guide alignment segments in world coordinates.
    pub align_guides: Vec<GuideSegment>,
    /// Rounded world left edge of the moved union.
    pub x: i64,
    /// Rounded world top edge of the moved union.
    pub y: i64,
    /// Enabled grid size in world pixels.
    pub snap: Option<u32>,
    /// Screen anchor centred below the moved union.
    pub hud: [f64; 2],
    /// Exact demo snap readout.
    pub snap_label: Option<String>,
}

fn outline_bounds(item: &ref_editor::Node, bounds: [f64; 4]) -> [f64; 4] {
    // Only an *open* path overhangs its placement box by half the stroke: a closed path's ink is
    // inside it, so its selection frame (`select::overlay`) is the plain box and the drag border
    // must not jump outward by `stroke_width / 2` the moment the drag starts.
    if crate::markup::is_open_path(item) {
        let [left, top, right, bottom] = crate::select::padded_bounds(item);
        return [left, top, right - left, bottom - top];
    }
    bounds
}

fn union_bounds(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let left = a[0].min(b[0]);
    let top = a[1].min(b[1]);
    let right = (a[0] + a[2]).max(b[0] + b[2]);
    let bottom = (a[1] + a[3]).max(b[1] + b[3]);
    [left, top, right - left, bottom - top]
}

/// `.drag-hud` horizontal coordinate label.
pub const X_LABEL: &str = "X";
/// `.drag-hud` vertical coordinate label.
pub const Y_LABEL: &str = "Y";

/// The angle HUD above an item while its rotate handle is dragged (`24-crop-rotate.html` `.angle-hud`).
#[derive(Clone, Debug, PartialEq)]
pub struct RotateView {
    /// The item's current angle, like "-15°".
    pub angle: String,
    /// The snap hint shown after the angle.
    pub hint: &'static str,
    /// Screen point the HUD's top edge centres on.
    pub hud: [f64; 2],
}

/// Rotation snaps to this step while Shift is held (`transform::rotate`).
pub const ROTATE_HINT: &str = "Shift snap 15°";

impl Core {
    /// Return a drag presentation only after a Move gesture has produced a preview.
    pub fn drag_view(&self) -> Option<DragView> {
        if self.waiting_for_access() { return None; }
        let State::Move { originals, had_preview: true, .. } = &self.gesture.state else { return None };
        let board = self.board.as_ref()?;
        let screen = |r: [f64; 4]| self.camera.rect_to_screen(r);
        let ghosts = originals
            .iter()
            .map(|n| {
                // Measured exactly like the live `active` box below: a text or note keeps its on-screen
                // size, so a ghost taken from the stored size would change height at other zooms.
                let n = crate::text::on_screen(n, self.camera.zoom);
                screen(outline_bounds(&n, arrange::bounds(&n)))
            })
            .collect();
        // The drag border sits above the artwork. Keep its bounds outside the ink while
        // the position readout and grid guides still track the item's placement bounds.
        let (union, outline) = originals.iter().filter_map(|n| board.get(&n.id))
            .map(|item| {
                let item = crate::text::on_screen(item, self.camera.zoom);
                let bounds = arrange::bounds(&item);
                (bounds, outline_bounds(&item, bounds))
            })
            .reduce(|(bounds, outline), (next_bounds, next_outline)| {
                (union_bounds(bounds, next_bounds), union_bounds(outline, next_outline))
            })?;
        let active = screen(outline);
        let position = screen(union);
        let snap = if !self.drag_snap_disabled && self.settings.get("snap") == Some(&Value::Bool(true)) {
            Some(match self.settings.get("gridSize") { Some(Value::Int(n)) => *n as u32, _ => 24 })
        } else { None };
        Some(DragView {
            ghosts, active, guides: snap.map(|_| [position[0], position[1]]),
            align_guides: self.align_guides.clone(),
            x: union[0].round() as i64, y: union[1].round() as i64, snap,
            hud: [active[0] + active[2] / 2., active[1] + active[3] + theme::DRAG_HUD_OFFSET as f64],
            snap_label: snap.map(|n| format!("Snap {n} px")),
        })
    }

    /// Return the angle HUD once a rotate gesture has turned its item, clear of the pointer and dragged zone.
    pub fn rotate_view(&self) -> Option<RotateView> {
        if self.waiting_for_access() { return None; }
        let State::Rotate { target, rotation, edge, pointer, had_preview: true, .. } = &self.gesture.state else {
            return None;
        };
        let ov = match target {
            crate::gesture::TransformTarget::Item(original) => {
                let item = self.board.as_ref()?.get(&original.id)?;
                crate::select::overlay(&crate::text::on_screen(item, self.camera.zoom), &self.camera, None)
            }
            crate::gesture::TransformTarget::Group { .. } => self.group_selection_overlay()?,
        };
        let [bx, by, bw, bh] = ov.screen_box;
        let cx = bx + bw / 2.;
        let cy = by + bh / 2.;
        let hud_w = theme::ROTATE_HUD_W as f64;
        let hud_h = theme::CTL_SM as f64;
        let half_w = hud_w / 2.;
        let lift = theme::ROTATE_HUD_LIFT as f64;
        let gap = lift - hud_h;
        let zone_box = ov.rotate_zones.iter().find(|z| z.edge == *edge).map(zone_bounds);
        let ptr_pad = theme::ROTATE_HUD_POINTER_PAD as f64;
        let ptr_box = [
            pointer[0] - ptr_pad,
            pointer[1] - ptr_pad,
            pointer[0] + ptr_pad,
            pointer[1] + ptr_pad,
        ];
        let candidates = [
            [cx, by - lift],
            [cx, by + bh + gap],
            [bx + bw + gap + half_w, cy - hud_h / 2.],
            [bx - gap - half_w, cy - hud_h / 2.],
        ];
        let clear = |anchor: [f64; 2]| -> bool {
            let hud_box = [anchor[0] - half_w, anchor[1], anchor[0] + half_w, anchor[1] + hud_h];
            if boxes_overlap(hud_box, ptr_box) {
                return false;
            }
            if let Some(zb) = zone_box && boxes_overlap(hud_box, zb) {
                return false;
            }
            true
        };
        let in_window = |anchor: [f64; 2]| -> bool {
            let [vx, vy, vw, vh] = self.viewport;
            if vw <= 0. || vh <= 0. {
                return true;
            }
            let pad = theme::SPACE_8 as f64;
            let min_x = pad;
            let max_x = vx * 2. + vw - pad;
            // Canvas-first: the viewport already is the whole window, so there is no inset to add back.
            let (inset_top, inset_bottom) = if self.canvas_first() {
                (0., 0.)
            } else {
                (f64::from(theme::VIEW_INSET_TOP), f64::from(theme::VIEW_INSET_BOTTOM))
            };
            let min_y = (vy - inset_top).max(pad);
            let max_y = vy + vh + inset_bottom - pad;
            let hud_box = [anchor[0] - half_w, anchor[1], anchor[0] + half_w, anchor[1] + hud_h];
            hud_box[0] >= min_x && hud_box[1] >= min_y && hud_box[2] <= max_x && hud_box[3] <= max_y
        };
        let hud = candidates
            .iter()
            .copied()
            .find(|&c| clear(c) && in_window(c))
            .or_else(|| candidates.iter().copied().find(|&c| clear(c)))
            .unwrap_or(candidates[0]);
        let mut angle = rotation.rem_euclid(360.).round() as i64;
        if angle > 180 { angle -= 360; }
        Some(RotateView {
            angle: format!("{angle}°"),
            hint: ROTATE_HINT,
            hud,
        })
    }

    /// Whether board islands should use the receded chrome treatment.
    pub fn chrome_receded(&self) -> bool { self.drag_view().is_some() }

    /// Exact quiet pill copy while dragging with snapping enabled.
    pub fn snap_pill(&self) -> Option<&'static str> {
        self.drag_view().and_then(|v| v.snap.map(|_| "Snap to grid"))
    }
}

fn zone_bounds(zone: &crate::select::RotateZone) -> [f64; 4] {
    let pad = theme::ROTATE_HUD_ZONE_PAD as f64;
    let ex = zone.tangent[0].abs() * zone.half_width + zone.normal[0].abs() * zone.half_depth + pad;
    let ey = zone.tangent[1].abs() * zone.half_width + zone.normal[1].abs() * zone.half_depth + pad;
    [zone.center[0] - ex, zone.center[1] - ey, zone.center[0] + ex, zone.center[1] + ey]
}

fn boxes_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

const ALIGN_PAIRS: [(usize, usize); 5] = [(0, 0), (0, 2), (2, 0), (2, 2), (1, 1)];
const ALIGN_EPS: f64 = 1e-4;

/// Compute the nearest smart-guide snap delta `(dx, dy)` and world-space guide segments for
/// `moving` (`[x, y, w, h]`) against `candidates` within [`SMART_GUIDE_THRESHOLD_PX`] screen px.
pub fn snap_to_guides(
    moving: [f64; 4],
    candidates: &[[f64; 4]],
    zoom: f64,
) -> (Option<f64>, Option<f64>, Vec<GuideSegment>) {
    let thresh = SMART_GUIDE_THRESHOLD_PX / zoom.max(1e-6);
    let m_x = [moving[0], moving[0] + moving[2] / 2., moving[0] + moving[2]];
    let m_y = [moving[1], moving[1] + moving[3] / 2., moving[1] + moving[3]];
    let mut best_dx: Option<f64> = None;
    let mut best_dy: Option<f64> = None;
    for c in candidates {
        let c_x = [c[0], c[0] + c[2] / 2., c[0] + c[2]];
        let c_y = [c[1], c[1] + c[3] / 2., c[1] + c[3]];
        for (mi, ci) in ALIGN_PAIRS {
            let dx = c_x[ci] - m_x[mi];
            if dx.abs() <= thresh && best_dx.is_none_or(|prev| dx.abs() < prev.abs()) {
                best_dx = Some(dx);
            }
            let dy = c_y[ci] - m_y[mi];
            if dy.abs() <= thresh && best_dy.is_none_or(|prev| dy.abs() < prev.abs()) {
                best_dy = Some(dy);
            }
        }
    }
    let dx = best_dx.unwrap_or(0.);
    let dy = best_dy.unwrap_or(0.);
    let sm = [moving[0] + dx, moving[1] + dy, moving[2], moving[3]];
    let sm_x = [sm[0], sm[0] + sm[2] / 2., sm[0] + sm[2]];
    let sm_y = [sm[1], sm[1] + sm[3] / 2., sm[1] + sm[3]];
    let mut v_lines: Vec<(f64, f64, f64)> = Vec::new();
    let mut h_lines: Vec<(f64, f64, f64)> = Vec::new();
    for c in candidates {
        let c_x = [c[0], c[0] + c[2] / 2., c[0] + c[2]];
        let c_y = [c[1], c[1] + c[3] / 2., c[1] + c[3]];
        if best_dx.is_some() {
            for (mi, ci) in ALIGN_PAIRS {
                if (c_x[ci] - sm_x[mi]).abs() <= ALIGN_EPS {
                    let x = sm_x[mi];
                    let y0 = sm[1].min(c[1]);
                    let y1 = (sm[1] + sm[3]).max(c[1] + c[3]);
                    if let Some(line) = v_lines.iter_mut().find(|l| (l.0 - x).abs() <= 1e-3) {
                        line.1 = line.1.min(y0);
                        line.2 = line.2.max(y1);
                    } else {
                        v_lines.push((x, y0, y1));
                    }
                }
            }
        }
        if best_dy.is_some() {
            for (mi, ci) in ALIGN_PAIRS {
                if (c_y[ci] - sm_y[mi]).abs() <= ALIGN_EPS {
                    let y = sm_y[mi];
                    let x0 = sm[0].min(c[0]);
                    let x1 = (sm[0] + sm[2]).max(c[0] + c[2]);
                    if let Some(line) = h_lines.iter_mut().find(|l| (l.0 - y).abs() <= 1e-3) {
                        line.1 = line.1.min(x0);
                        line.2 = line.2.max(x1);
                    } else {
                        h_lines.push((y, x0, x1));
                    }
                }
            }
        }
    }
    let mut guides = Vec::with_capacity(v_lines.len() + h_lines.len());
    for (x, y0, y1) in v_lines {
        guides.push(GuideSegment { from: [x, y0], to: [x, y1] });
    }
    for (y, x0, x1) in h_lines {
        guides.push(GuideSegment { from: [x0, y], to: [x1, y] });
    }
    (best_dx, best_dy, guides)
}

#[cfg(test)]
pub(crate) fn apply_move_snap(
    core: &Core,
    nodes: &mut [ref_editor::Node],
    snap_disabled: bool,
) -> Vec<GuideSegment> {
    apply_move_snap_with(core, nodes, snap_disabled, false)
}

pub(crate) fn apply_move_snap_with(
    core: &Core,
    nodes: &mut [ref_editor::Node],
    snap_disabled: bool,
    force_guides: bool,
) -> Vec<GuideSegment> {
    if (snap_disabled && !force_guides) || nodes.is_empty() {
        return Vec::new();
    }
    let grid_on = !snap_disabled && core.settings.get("snap") == Some(&Value::Bool(true));
    let guides_on = force_guides || (!snap_disabled && core.settings.get("smartGuides") != Some(&Value::Bool(false)));
    let (gx, gy, guides) = if guides_on && let Some(board) = core.board.as_ref() {
        let union = nodes.iter().map(arrange::bounds).reduce(union_bounds).unwrap();
        let moving_ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let vp_world = (core.viewport[2] > 0. && core.viewport[3] > 0.).then(|| {
            let tl = core.camera.to_world([core.viewport[0], core.viewport[1]]);
            let br = core.camera.to_world([
                core.viewport[0] + core.viewport[2],
                core.viewport[1] + core.viewport[3],
            ]);
            [tl[0].min(br[0]), tl[1].min(br[1]), tl[0].max(br[0]), tl[1].max(br[1])]
        });
        let candidates: Vec<[f64; 4]> = board
            .items()
            .into_iter()
            .filter(|it| {
                it.id != crate::gesture::PREVIEW_CREATE_ID
                    && !moving_ids.contains(&it.id.as_str())
                    && core.modes.shows(it)
                    && !(it.kind == ref_editor::Kind::Connector
                        && (it.start_binding.as_deref().is_some_and(|b| moving_ids.contains(&b))
                            || it.end_binding.as_deref().is_some_and(|b| moving_ids.contains(&b))))
            })
            .map(|it| arrange::bounds(&crate::text::on_screen(it, core.camera.zoom)))
            .filter(|r| {
                vp_world.is_none_or(|vp| {
                    r[0] + r[2] >= vp[0] && r[0] <= vp[2] && r[1] + r[3] >= vp[1] && r[1] <= vp[3]
                })
            })
            .collect();
        snap_to_guides(union, &candidates, core.camera.zoom)
    } else {
        (None, None, Vec::new())
    };
    let grid_size = match core.settings.get("gridSize") { Some(Value::Int(n)) => *n as f64, _ => 24. };
    for node in nodes {
        if let Some(dx) = gx {
            node.x += dx;
        } else if grid_on {
            node.x = (node.x / grid_size).round() * grid_size;
        }
        if let Some(dy) = gy {
            node.y += dy;
        } else if grid_on {
            node.y = (node.y / grid_size).round() * grid_size;
        }
    }
    guides
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Store, doc::Board, gesture::{Button, Pointer}, tool::{self, Tool}};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    /// The gesture state a click-drag has once it has produced a preview, without pointer traffic.
    fn move_state(originals: Vec<ref_editor::Node>) -> State {
        State::Move {
            start: [0., 0.],
            start_screen: [0., 0.],
            originals,
            had_preview: true,
            coarse: false,
            held_at: None,
        }
    }

    #[test]
    fn a_closed_path_drag_border_matches_its_selection_frame() {
        let mut item = tool::place(Tool::Rectangle, [300., 300.], 1., 0).unwrap();
        item.id = "p1".into();
        // A shape drawn with the pen: a closed path whose ink lies inside its placement box, so its
        // selection frame is the plain box and the drag border must not grow by half the stroke.
        item.kind = ref_editor::Kind::Path;
        item.points = vec![[0., 0.], [240., 0.], [240., 160.], [0., 160.], [0., 0.]];
        item.stroke_width = 40.;
        let mut core = Core::new(Box::new(NullStore), 1);
        let state = Default::default();
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &state);
        core.dispatch(Event::Open(Board::from_items("Board", vec![item.clone()], 1).unwrap()), &state);
        let frame = core.camera().rect_to_screen(arrange::bounds(&item));
        core.gesture.state = move_state(vec![item]);
        let view = core.drag_view().unwrap();
        assert_eq!(view.ghosts, vec![frame], "the ghost stays on the selection frame");
        assert_eq!(view.active, frame, "the drag border must not jump outward by half the stroke");
    }

    #[test]
    fn a_text_ghost_keeps_the_screen_height_of_the_live_box() {
        let mut item = tool::place(Tool::Note, [400., 400.], 1., 0).unwrap();
        item.id = "n1".into();
        // Text and notes keep their on-screen size: at any other zoom the box drawn is unchanged.
        item.keep_screen_size = true;
        let mut core = Core::new(Box::new(NullStore), 1);
        let state = Default::default();
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &state);
        core.dispatch(Event::Open(Board::from_items("Board", vec![item.clone()], 1).unwrap()), &state);
        core.camera.zoom = 0.5;
        let zoom = core.camera.zoom;
        assert_ne!(zoom, 1., "the test needs a zoom where the on-screen size differs");
        let height = crate::text::on_screen(&item, zoom).height * zoom;
        core.gesture.state = move_state(vec![item]);
        let view = core.drag_view().unwrap();
        assert_eq!(view.ghosts[0][3], height, "the ghost is measured like the live box");
        assert_eq!(view.active[3], height, "and so is the border drawn around it");
    }

    #[test]
    fn a_click_that_jitters_a_pixel_is_not_a_move() {
        let mut item = tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        item.kind = ref_editor::Kind::Image;
        item.id = "image".into();
        let before = item.clone();
        let mut core = Core::new(Box::new(NullStore), 1);
        let state = Default::default();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &state);
        let b = arrange::bounds(&before);
        let at = core.camera().to_screen([b[0] + b[2] / 2., b[1] + b[3] / 2.]);
        let pointer = |at| Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false,
            ctrl: false, clicks: 1, space: false, held: None, pressure: None };
        core.dispatch(Event::PointerDown(pointer(at)), &state);
        let jitter = [at[0] + 2., at[1] + 1.];
        core.dispatch(Event::PointerMove(pointer(jitter)), &state);
        assert!(core.drag_view().is_none(), "no drag border, HUD or dimmed dock for a jittery click");
        assert!(!core.working(), "the bars stay up");
        core.dispatch(Event::PointerUp(pointer(jitter)), &state);
        let after = core.board().unwrap().get("image").unwrap();
        assert_eq!((after.x, after.y), (before.x, before.y), "no 1 px nudge is committed");
        assert_eq!(core.selection(), ["image".to_string()], "the click still selects");
    }

    #[test]
    fn moved_image_exposes_original_ghost_until_pointer_up() {
        let mut item = tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        item.kind = ref_editor::Kind::Image;
        item.id = "image".into();
        let id = item.id.clone();
        let original = arrange::bounds(&item);
        let mut core = Core::new(Box::new(NullStore), 1);
        let state = Default::default();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &state);
        let camera = core.camera();
        let [x, y] = camera.to_screen([original[0], original[1]]);
        let ghost = [x, y, original[2] * camera.zoom, original[3] * camera.zoom];
        let at = [x + ghost[2] / 2., y + ghost[3] / 2.];
        let pointer = |at| Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false,
            ctrl: false, clicks: 1, space: false, held: None, pressure: None };
        core.dispatch(Event::PointerDown(pointer(at)), &state);
        assert!(core.drag_view().is_none());
        let moved = [at[0] + 32., at[1] + 15.];
        core.dispatch(Event::PointerMove(pointer(moved)), &state);
        let view = core.drag_view().unwrap();
        assert_eq!(view.ghosts, vec![ghost]);
        let item = core.board().unwrap().get(&id).unwrap();
        assert_eq!((view.x, view.y), (item.x.round() as i64, item.y.round() as i64));
        core.dispatch(Event::PointerUp(pointer(moved)), &state);
        assert!(core.drag_view().is_none());
    }

    #[test]
    fn rotate_hud_avoids_pointer_and_dragged_zone() {
        let mut item = tool::place(Tool::Rectangle, [300., 300.], 1., 0).unwrap();
        item.id = "r1".into();
        item.x = 200.;
        item.y = 200.;
        item.width = 200.;
        item.height = 200.;
        let mut core = Core::new(Box::new(NullStore), 1);
        let state = Default::default();
        core.dispatch(Event::Viewport([68., 76., 1304., 760.]), &state);
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &state);
        let pointer = |at, shift| Pointer { at, button: Button::Left, shift, alt: false, cmd: false,
            ctrl: false, clicks: 1, space: false, held: None, pressure: None };
        // Select the item.
        core.dispatch(Event::PointerDown(pointer([300., 300.], false)), &state);
        core.dispatch(Event::PointerUp(pointer([300., 300.], false)), &state);

        // Press the top rotate zone and drag pointer straight into the default above-box HUD spot.
        core.dispatch(Event::PointerDown(pointer([300., 186.], false)), &state);
        let ptr = [302., 155.];
        core.dispatch(Event::PointerMove(pointer(ptr, false)), &state);
        let view = core.rotate_view().expect("rotate HUD visible");
        let half_w = theme::ROTATE_HUD_W as f64 / 2.;
        let hud_box = [view.hud[0] - half_w, view.hud[1], view.hud[0] + half_w, view.hud[1] + theme::CTL_SM as f64];
        let ptr_box = [ptr[0] - 10., ptr[1] - 10., ptr[0] + 10., ptr[1] + 10.];
        assert!(!boxes_overlap(hud_box, ptr_box), "HUD {hud_box:?} overlapped pointer {ptr:?}");
        // Should have flipped below the item rather than sitting on the pointer above it.
        assert!(view.hud[1] > 400., "expected HUD below item, got {:?}", view.hud);
    }

    #[test]
    fn smart_guides_snap_nearest_edge_within_threshold_and_respect_modifier() {
        let near = [100., 0., 100., 100.];
        let nearer = [105., 300., 100., 100.];
        // Moving left edge at 104 is 4 px from `near` (100) and 1 px from `nearer` (105): picks nearer (+1).
        let (dx, dy, guides) = snap_to_guides([104., 150., 60., 60.], &[near, nearer], 1.0);
        assert_eq!(dx, Some(1.0));
        assert_eq!(dy, None);
        assert_eq!(guides, vec![GuideSegment { from: [105., 150.], to: [105., 400.] }]);

        // Beyond 6 px screen threshold: no snap and no guides.
        let (dx, dy, guides) = snap_to_guides([107., 150., 60., 60.], &[near], 1.0);
        assert_eq!((dx, dy), (None, None));
        assert!(guides.is_empty());

        // At zoom = 2.0, 6 screen px = 3 world units: 4 world units does not snap, 2.5 does.
        assert_eq!(snap_to_guides([104., 150., 60., 60.], &[near], 2.0).0, None);
        assert_eq!(snap_to_guides([102.5, 150., 60., 60.], &[near], 2.0).0, Some(-2.5));

        // End-to-end move drag reports world-space segments in drag_view, and Cmd (Mac) disables guides.
        let mut target = tool::place(Tool::Rectangle, [100., 0.], 1., 0).unwrap();
        target.id = "t".into(); target.x = 100.; target.y = 0.; target.width = 100.; target.height = 100.;
        let mut mover = tool::place(Tool::Rectangle, [120., 200.], 1., 0).unwrap();
        mover.id = "m".into(); mover.x = 120.; mover.y = 200.; mover.width = 80.; mover.height = 80.;
        let mut core = Core::new(Box::new(NullStore), 1);
        let state = Default::default();
        core.dispatch(Event::Open(Board::from_items("Board", vec![target, mover], 1).unwrap()), &state);
        let ptr = |at, cmd| Pointer { at, button: Button::Left, shift: false, alt: false, cmd,
            ctrl: false, clicks: 1, space: false, held: None, pressure: None };
        core.dispatch(Event::PointerDown(ptr([150., 240.], false)), &state);
        // Move left by 17 px -> mover.x = 103 (within 6 px of target.x = 100) -> snaps to 100.
        core.dispatch(Event::PointerMove(ptr([133., 240.], false)), &state);
        assert_eq!(core.board().unwrap().get("m").unwrap().x, 100.);
        assert_eq!(core.drag_view().unwrap().align_guides, vec![GuideSegment { from: [100., 0.], to: [100., 280.] }]);
        // Holding Cmd disables snapping and clears guides.
        core.dispatch(Event::PointerMove(ptr([133., 240.], true)), &state);
        assert_eq!(core.board().unwrap().get("m").unwrap().x, 103.);
        assert!(core.drag_view().unwrap().align_guides.is_empty());
        core.dispatch(Event::PointerUp(ptr([133., 240.], false)), &state);
        assert_eq!(core.board().unwrap().get("m").unwrap().x, 100.);
    }
}

//! Builds canvas frames from the core, the same way for the desktop and the web viewer.
use crate::board::{self, GRID, SELECTION, SHEET};
use crate::frame::{Draw, Frame, Node, ROOT, Shape};
use crate::overlay::Overlay;
use ref_core::camera::Camera;
use ref_core::select::{HandleMetrics, Marquee, SelectionOverlay};
use ref_core::{Core, theme};
use ref_editor::{Kind, LineEnd, Node as Item, ShapeKind, StrokeStyle, Table, TextFormat};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// What decides which items the canvas shows; a change re-sends every item.
pub type ModeKey = (bool, Option<usize>, bool, bool, ref_core::CanvasStyle);
pub fn mode_key(core: &Core) -> ModeKey {
    let m = core.modes();
    (m.overlay, m.slideshow.as_ref().map(|s| s.index), core.cropping(), core.waiting_for_access(), core.canvas_style())
}

fn comment_card_open(core: &Core) -> bool { core.panel(ref_core::ui::Panel::ItemComments).is_some() }
/// Whether a floating editor sits on the selection in place of its frame and handles.
pub fn frame_covered(core: &Core) -> bool {
    comment_card_open(core) || core.drag_view().is_some() || (core.selection().len() == 1 && core.panel(ref_core::ui::Panel::Table).is_some())
}

fn hidden_text(_id: &str) -> bool { false }

fn marquee_subpaths(cam: &Camera, marquee: &Marquee) -> Vec<(bool, Vec<[f64; 2]>)> {
    match marquee {
        Marquee::Lasso(points) if points.len() >= 2 => {
            vec![(points.len() >= 3, points.iter().map(|&p| cam.to_screen(p)).collect())]
        }
        Marquee::Ellipse { center, radii, rotation } if *rotation != 0.0 => {
            let (sin, cos) = rotation.to_radians().sin_cos();
            let points = (0..64).map(|i| {
                let (v, u) = (std::f64::consts::TAU * f64::from(i) / 64.0).sin_cos();
                let (x, y) = (radii[0] * u, radii[1] * v);
                cam.to_screen([center[0] + x * cos - y * sin, center[1] + x * sin + y * cos])
            }).collect();
            vec![(true, points)]
        }
        _ => Vec::new(),
    }
}

fn marquee_shape<'a>(
    cam: &Camera,
    marquee: &Marquee,
    paths: &'a [(bool, Vec<[f64; 2]>)],
) -> Option<Shape<'a>> {
    if !paths.is_empty() {
        return Some(Shape::Paths(paths));
    }
    match marquee {
        Marquee::Rect(r) => Some(Shape::Rect(cam.rect_to_screen(*r).map(|v| v as f32))),
        Marquee::Ellipse { center, radii, .. } => {
            let [x, y] = cam.to_screen(*center);
            Some(Shape::Ellipse([x as f32, y as f32, (radii[0] * cam.zoom) as f32, (radii[1] * cam.zoom) as f32]))
        }
        Marquee::Lasso(_) => None,
    }
}

/// Hide the canvas table item while the native in-place DOM editor covers it at editable size.
fn hidden_editing_table(core: &Core, item: &Item) -> bool {
    let zoom = core.camera().zoom;
    core.editing_table() == Some(item.id.as_str())
        && core.panel(ref_core::ui::Panel::Table).is_some()
        && item.width * zoom >= 24.
        && item.height * zoom >= 16.
}

fn item_corner(item: &Item, local: [f64; 2]) -> [f64; 2] {
    if item.rotation == 0. {
        return [item.x + local[0], item.y + local[1]];
    }
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let dx = local[0] - item.width / 2.;
    let dy = local[1] - item.height / 2.;
    [item.x + item.width / 2. + dx * ca - dy * sa, item.y + item.height / 2. + dx * sa + dy * ca]
}

fn item_local_transformed(item: &Item, local: [f64; 2]) -> [f64; 2] {
    let x = if item.flip_x { item.width - local[0] } else { local[0] };
    let y = if item.flip_y { item.height - local[1] } else { local[1] };
    item_corner(item, [x, y])
}

fn resolve_item<'a>(core: &'a Core, item: &'a Item, zoom: f64) -> std::borrow::Cow<'a, Item> {
    let item = core.render_item(item);
    if item.kind == Kind::Connector && (item.start_binding.is_some() || item.end_binding.is_some()) {
        let from = item
            .start_binding
            .as_deref()
            .and_then(|id| core.render_item_by_id(id))
            .map(|n| ref_core::text::on_screen(n.as_ref(), zoom).into_owned());
        let to = item
            .end_binding
            .as_deref()
            .and_then(|id| core.render_item_by_id(id))
            .map(|n| ref_core::text::on_screen(n.as_ref(), zoom).into_owned());
        let gap = ref_core::markup::connector_gap(zoom);
        return std::borrow::Cow::Owned(ref_core::markup::resolve_connector_node(
            item.as_ref(),
            from.as_ref(),
            to.as_ref(),
            gap,
        ));
    }
    match item {
        std::borrow::Cow::Borrowed(b) => ref_core::text::on_screen(b, zoom),
        std::borrow::Cow::Owned(o) => std::borrow::Cow::Owned(ref_core::text::on_screen(&o, zoom).into_owned()),
    }
}

fn connector_hover_subpaths(cam: &Camera, item: &Item) -> Vec<(bool, Vec<[f64; 2]>)> {
    if matches!(item.kind, Kind::Rectangle | Kind::Ellipse) {
        ref_core::markup::shape_outline(item)
            .into_iter()
            .filter(|loop_pts| loop_pts.len() >= 3)
            .map(|loop_pts| {
                let pts = loop_pts
                    .into_iter()
                    .map(|p| cam.to_screen(item_local_transformed(item, [f64::from(p[0]), f64::from(p[1])])))
                    .collect();
                (true, pts)
            })
            .collect()
    } else {
        let corners = [
            cam.to_screen(item_corner(item, [0., 0.])),
            cam.to_screen(item_corner(item, [item.width, 0.])),
            cam.to_screen(item_corner(item, [item.width, item.height])),
            cam.to_screen(item_corner(item, [0., item.height])),
        ];
        vec![(true, corners.to_vec())]
    }
}

/// Frame state one canvas keeps between sends.
pub struct SceneBuilder {
    pub seq: u32,
    /// Canvas size in logical pixels and its device pixel ratio.
    pub size: [f32; 2],
    pub dpr: f32,
    /// Item ids in the order the last full frame drew them.
    pub rendered_ids: Vec<String>,
    /// Zoom the "keep size on screen" notes were last drawn at; they only need drawing again when it changes.
    pub screen_size_zoom: Cell<f64>,
    /// The rubber-band rectangle from `Effect::Marquee`, in world units.
    pub marquee: Option<[f64; 4]>,
    /// When enabled (web editor), [`Self::items`] omits `board::content` for items whose visual
    /// content matches what was last sent, emitting only the node transform (`board::place`).
    /// Defaults to `false` so desktop frames stay byte-identical.
    pub light_moves: bool,
    extent: Cell<Option<Option<[f64; 4]>>>,
    content_hashes: RefCell<HashMap<String, (usize, [u64; 2])>>,
}

impl Default for SceneBuilder {
    fn default() -> Self { Self::new([0., 0.], 2.) }
}

impl SceneBuilder {
    pub fn new(size: [f32; 2], dpr: f32) -> Self {
        Self {
            seq: 0,
            size,
            dpr,
            rendered_ids: Vec::new(),
            screen_size_zoom: Cell::new(f64::NAN),
            marquee: None,
            light_moves: false,
            extent: Cell::new(None),
            content_hashes: RefCell::new(HashMap::new()),
        }
    }
    /// Enable or disable transform-only item updates in [`Self::items`].
    pub fn with_light_moves(mut self, on: bool) -> Self {
        self.light_moves = on;
        self
    }
    /// Drops the cached board extent; call when items change or another board opens.
    pub fn forget_extent(&self) { self.extent.set(None); }
    /// Map a board item id to its `ref-scene` body node id from the last sent scene, if rendered.
    pub fn node_id_for_item(&self, item_id: &str) -> Option<u32> {
        self.rendered_ids
            .iter()
            .position(|id| id == item_id)
            .map(crate::board::body)
    }
    /// Build the DOM overlay list using this scene's logical canvas size.
    pub fn overlay(&self, core: &Core) -> Overlay {
        self.overlay_with(core, None, false)
    }
    /// Build the DOM overlay list with hover pointer position and spacebar pan state.
    pub fn overlay_with(&self, core: &Core, pointer: Option<[f64; 2]>, space: bool) -> Overlay {
        let viewport = (self.size[0] > 0.0 && self.size[1] > 0.0).then_some(self.size);
        crate::overlay::overlay_with(core, viewport, pointer, space)
    }
    /// The board's item extent (cached).
    pub fn work(&self, core: &Core) -> Option<[f64; 4]> {
        let value = self.extent.get().unwrap_or_else(|| {
            let items: Vec<_> = core.board()?.items().into_iter().map(|i| core.render_item(i)).collect();
            let refs: Vec<&Item> = items.iter().map(|i| i.as_ref()).collect();
            ref_core::camera::extent(&refs)
        });
        self.extent.set(Some(value));
        value
    }
    /// An empty canvas (desktop `clear_canvas`).
    pub fn clear(&mut self, core: &Core) -> Vec<u8> {
        let mut f = self.frame(core);
        f.reset();
        self.rendered_ids.clear();
        self.content_hashes.borrow_mut().clear();
        f.finish()
    }
    /// A new frame with the header for the current mode, size and filters.
    pub fn frame(&mut self, core: &Core) -> Frame {
        self.seq = self.seq.wrapping_add(1);
        let style = core.canvas_style();
        let vc = core.view_check();
        let (mode, param) = (vc.filter.shader_mode(), vc.shader_param());
        if core.modes().overlay {
            return Frame::new(self.seq, self.size[0], self.size[1], self.dpr, 0, style.dark_canvas)
                .transparent()
                .view_filter(mode, param);
        }
        if core.modes().slideshow.is_some() {
            return Frame::new(self.seq, self.size[0], self.size[1], self.dpr, theme::SLIDESHOW_BG, true)
                .view_filter(mode, param);
        }
        let clear = if !core.board_visible() || self.work(core).is_some() {
            style.void_color
        } else {
            style.sheet_fill
        };
        Frame::new(self.seq, self.size[0], self.size[1], self.dpr, clear, style.dark_canvas)
            .view_filter(mode, param)
    }
    /// The camera, grid, sheet and selection overlay; every frame ends with these.
    pub fn view_parts(&self, core: &Core, f: &mut Frame) {
        let cam = core.camera();
        let style = core.canvas_style();
        board::world(f, cam.x, cam.y, cam.zoom, cam.flip_x);
        // Studio's grid: the step doubles so dots/lines stay 24 to 48 pixels apart.
        if let Some(grid_style) = style.grid_style {
            let spacing = 2f64.powf((24. / cam.zoom.max(0.02)).log2().ceil()) * cam.zoom;
            f.grid(GRID, grid_style, self.size, spacing as f32, [cam.x.rem_euclid(spacing) as f32, cam.y.rem_euclid(spacing) as f32]);
        }
        if !core.board_visible() {
            f.node(&Node { id: SHEET, parent: ROOT, kind: 1, visible: false, z: -2., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
            f.node(&Node { id: SELECTION, parent: ROOT, kind: 1, visible: false, z: 2., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
            return;
        }
        // "Keep size on screen" notes and bound connectors change world geometry with zoom, so re-draw them
        // whenever zoom changes (item edits and full sends already draw them at the current zoom).
        if self.screen_size_zoom.replace(cam.zoom) != cam.zoom
            && let Some(board) = core.board()
        {
            let mut hashes = self.light_moves.then(|| self.content_hashes.borrow_mut());
            for (index, item) in board.items().iter().enumerate().filter(|(_, i)| {
                i.keep_screen_size
                    || (i.kind == Kind::Connector && (i.start_binding.is_some() || i.end_binding.is_some()))
            }) {
                let item = &*resolve_item(core, item, cam.zoom);
                let hide = hidden_text(&item.id);
                let cropping = core.cropping() && core.selection().contains(&item.id);
                board::place(f, index, item, core.modes().shows(item), cropping);
                board::content(f, index, item, hide, cropping, style);
                if let Some(hashes) = hashes.as_deref_mut() {
                    let fp = content_fingerprint(item, hide, cropping, style);
                    hashes.insert(item.id.clone(), (index, fp));
                }
            }
        }
        // The overlay window has no backdrop at all (13-overlay-mode).
        let sheet = self.work(core).filter(|_| !core.modes().overlay && core.modes().slideshow.is_none()).and_then(|e| {
            let r = cam.rect_to_screen([e[0], e[1], e[2] - e[0], e[3] - e[1]]);
            let (x0, y0) = (r[0].max(-2.) as f32, r[1].max(-2.) as f32);
            let (x1, y1) = ((r[0] + r[2]).min(self.size[0] as f64 + 2.) as f32, (r[1] + r[3]).min(self.size[1] as f64 + 2.) as f32);
            (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
        });
        f.node(&Node { id: SHEET, parent: ROOT, kind: 1, visible: sheet.is_some(), z: -2., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
        if let Some([x0, y0, x1, y1]) = sheet {
            let (w, h) = (x1 - x0, y1 - y0);
            let edge = |r: [f32; 4]| Draw { shape: Shape::Rect(r), fill: style.sheet_edge, stroke: 0, width: 0. };
            f.graphics(SHEET, &[Draw { shape: Shape::Rect([x0, y0, w, h]), fill: style.sheet_fill, stroke: 0, width: 0. },
                edge([x0 - 0.5, y0 - 0.5, w + 1., 1.]), edge([x0 - 0.5, y1 - 0.5, w + 1., 1.]), edge([x0 - 0.5, y0 - 0.5, 1., h + 1.]), edge([x1 - 0.5, y0 - 0.5, 1., h + 1.])]);
        }
        let accent_pal = core.accent_palette();
        let accent = theme::resolve_color_with(theme::ACCENT, style.light_ui, &accent_pal);
        let handle_fill = theme::resolve_color_with(theme::WELL_BG, style.light_ui, &accent_pal);
        let multi_fill = theme::resolve_color_with(theme::MULTI_FILL, style.light_ui, &accent_pal);
        let marquee_fill = theme::resolve_color_with(theme::ACCENT_SOFT, style.light_ui, &accent_pal);
        let metrics = core.handle_metrics();
        // An item's open comment card shows its highlight ring instead of the selection frame (21-comments),
        // and the inline table editor carries its own gold edge (20-table).
        let show_selection = !frame_covered(core) && !core.cropping() && core.modes().slideshow.is_none();
        let group_ov = if show_selection && core.selection().len() > 1 {
            core.group_selection_overlay()
        } else {
            None
        };
        let selected_items: Vec<std::borrow::Cow<Item>> = if show_selection && group_ov.is_none() {
            core
                .board()
                .map(|board| {
                    core
                        .selection()
                        .iter()
                        .filter_map(|id| board.get(id))
                        .filter(|item| core.modes().shows(item))
                        .map(|item| resolve_item(core, item, cam.zoom))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let hover_target_paths: Vec<(bool, Vec<[f64; 2]>)> = core
            .connector_hover_target()
            .and_then(|id| {
                let board = core.board()?;
                let item = board.get(id)?;
                core.modes().shows(item).then(|| {
                    let resolved = resolve_item(core, item, cam.zoom);
                    connector_hover_subpaths(&cam, &resolved)
                })
            })
            .unwrap_or_default();
        let single_is_connector = matches!(
            selected_items.as_slice(),
            [single] if single.kind == Kind::Connector && single.points.len() >= 2
        );
        let group_path = group_ov.as_ref().map(|ov| {
            let [tl, tr, br, bl] = ov.corners;
            [tl, tr, br, bl, tl]
        });
        let mut rotated_paths: Vec<Vec<[f64; 2]>> = Vec::new();
        let item_outlines = if group_ov.is_some() { &[] } else { selected_items.as_slice() };
        for item in item_outlines {
            if item.kind == Kind::Connector && item.points.len() >= 2 {
                continue;
            }
            if item.rotation != 0. {
                let [bx, by, bw, bh] = ref_core::markup::ink_bounds(item);
                let tl = cam.to_screen(item_corner(item, [bx, by]));
                let tr = cam.to_screen(item_corner(item, [bx + bw, by]));
                let br = cam.to_screen(item_corner(item, [bx + bw, by + bh]));
                let bl = cam.to_screen(item_corner(item, [bx, by + bh]));
                rotated_paths.push(vec![tl, tr, br, bl, tl]);
            }
        }
        let single_ov: Option<SelectionOverlay> = if core.capabilities().edit
            && let [single] = selected_items.as_slice()
        {
            Some(ref_core::select::overlay_with(single, &cam, core.source_size(single), metrics))
        } else {
            None
        };
        let transform_ov = group_ov.as_ref().or(single_ov.as_ref());
        let rot_stem: Option<[[f64; 2]; 2]> = transform_ov.and_then(|ov| {
            let top_mid = [
                (ov.corners[0][0] + ov.corners[1][0]) * 0.5,
                (ov.corners[0][1] + ov.corners[1][1]) * 0.5,
            ];
            Some([top_mid, ov.rotate_handle?])
        });
        let param_handle: Option<[f64; 2]> = if core.capabilities().edit
            && let [single] = selected_items.as_slice()
            && !single.locked
        {
            ref_core::markup::shape_param_handle(single)
                .map(|(_, local)| cam.to_screen(item_corner(single, local)))
        } else {
            None
        };

        let mut draws: Vec<Draw> = Vec::new();
        let marquee = core.shaped_marquee();
        let marquee_paths = marquee.map(|m| marquee_subpaths(&cam, m)).unwrap_or_default();
        let saved_crop;
        let outline = if let Some(live) = core.crop_outline() {
            Some(live)
        } else {
            saved_crop = core.committed_crop_outline();
            saved_crop.as_ref()
        };
        let outline_paths = outline.map(|m| marquee_subpaths(&cam, m)).unwrap_or_default();
        if let Some(path) = &group_path {
            draws.push(Draw { shape: Shape::Path(path), fill: 0, stroke: accent, width: 1.5 });
        } else if let Some(r) = core.multi_selection_box() {
            let h = metrics.drawn_size;
            draws.push(Draw { shape: Shape::Round(r, theme::R_CHIP), fill: multi_fill, stroke: accent, width: theme::MULTI_STROKE });
            for (hx, hy) in [(0.,0.), (0.5,0.), (1.,0.), (1.,0.5), (1.,1.), (0.5,1.), (0.,1.), (0.,0.5)] {
                draws.push(Draw { shape: Shape::Round([r[0]+r[2]*hx-h/2., r[1]+r[3]*hy-h/2., h, h], theme::R_XS),
                    fill: handle_fill, stroke: accent, width: theme::MULTI_STROKE });
            }
        }
        if !hover_target_paths.is_empty() {
            draws.push(Draw {
                shape: Shape::Paths(&hover_target_paths),
                fill: marquee_fill,
                stroke: accent,
                width: 2.5,
            });
        }
        let mut path_idx = 0;
        for item in item_outlines {
            if item.kind == Kind::Connector && item.points.len() >= 2 {
                continue;
            }
            let [bx, by, bw, bh] = ref_core::markup::ink_bounds(item);
            if item.rotation == 0. {
                let r = cam.rect_to_screen([item.x + bx, item.y + by, bw, bh]).map(|v| v as f32);
                draws.push(Draw { shape: Shape::Rect(r), fill: 0, stroke: accent, width: 1.5 });
            } else {
                draws.push(Draw { shape: Shape::Path(&rotated_paths[path_idx]), fill: 0, stroke: accent, width: 1.5 });
                path_idx += 1;
            }
        }
        if let Some(ov) = transform_ov {
            if single_is_connector {
                let r = (metrics.drawn_size * 0.5).max(4.5);
                for pt in &ov.handles {
                    draws.push(Draw {
                        shape: Shape::Ellipse([pt[0] as f32, pt[1] as f32, r, r]),
                        fill: handle_fill,
                        stroke: accent,
                        width: 2.0,
                    });
                }
            } else {
                push_selection_handles(&mut draws, ov, rot_stem.as_ref().map(|s| s.as_slice()), param_handle, metrics, handle_fill, accent);
            }
        }
        if let Some(m) = self.marquee {
            let r = cam.rect_to_screen(m).map(|v| v as f32);
            draws.push(Draw { shape: Shape::Rect(r), fill: marquee_fill, stroke: accent, width: 1. });
        }
        if let Some(marquee) = marquee.filter(|m| !matches!(m, Marquee::Rect(_)))
            && let Some(shape) = marquee_shape(&cam, marquee, &marquee_paths)
        {
            let width = if matches!(marquee, Marquee::Lasso(_)) { 1.5 } else { 1. };
            draws.push(Draw { shape, fill: marquee_fill, stroke: accent, width });
        }
        if let Some(shape) = outline.and_then(|m| marquee_shape(&cam, m, &outline_paths)) {
            draws.push(Draw { shape, fill: 0, stroke: accent, width: 1.5 });
        }
        let peer_drafts = core.peer_drafts();
        enum PeerDraftBuf {
            Stroke { pts: Vec<[f64; 2]>, color: u32, width: f32 },
            Connector { pts: [[f64; 2]; 2], color: u32 },
            Marquee { marquee: Marquee, paths: Vec<(bool, Vec<[f64; 2]>)>, fill: u32, stroke: u32 },
            GhostBox { rect: [f32; 4], fill: u32, stroke: u32 },
        }
        let peer_draft_bufs: Vec<PeerDraftBuf> = peer_drafts
            .into_iter()
            .map(|draft| {
                let color = draft.color;
                match draft.kind {
                    ref_core::sync::PeerDraftKind::Stroke { points, width, highlighter } => {
                        let pts = points.into_iter().map(|p| cam.to_screen(p)).collect();
                        let stroke = if highlighter { (color & 0xffff_ff00) | 0x66 } else { color };
                        let w = (width * cam.zoom as f32).clamp(1.5, 64.0);
                        PeerDraftBuf::Stroke { pts, color: stroke, width: w }
                    }
                    ref_core::sync::PeerDraftKind::Connector { from, to } => {
                        PeerDraftBuf::Connector { pts: [cam.to_screen(from), cam.to_screen(to)], color }
                    }
                    ref_core::sync::PeerDraftKind::Crop(marquee) => {
                        let paths = marquee_subpaths(&cam, &marquee);
                        PeerDraftBuf::Marquee { marquee, paths, fill: 0, stroke: color }
                    }
                    ref_core::sync::PeerDraftKind::Marquee(marquee) => {
                        let paths = marquee_subpaths(&cam, &marquee);
                        let fill = (color & 0xffff_ff00) | theme::PEER_MARQUEE_ALPHA;
                        PeerDraftBuf::Marquee { marquee, paths, fill, stroke: color }
                    }
                    ref_core::sync::PeerDraftKind::GhostBox(rect) => {
                        let r = cam.rect_to_screen(rect).map(|v| v as f32);
                        let fill = (color & 0xffff_ff00) | theme::PEER_MARQUEE_ALPHA;
                        PeerDraftBuf::GhostBox { rect: r, fill, stroke: color }
                    }
                }
            })
            .collect();
        for buf in &peer_draft_bufs {
            match buf {
                PeerDraftBuf::Stroke { pts, color, width } if pts.len() >= 2 => {
                    draws.push(Draw { shape: Shape::Path(pts), fill: 0, stroke: *color, width: *width });
                }
                PeerDraftBuf::Connector { pts, color } => {
                    draws.push(Draw { shape: Shape::Path(pts), fill: 0, stroke: *color, width: 2.0 });
                    draws.push(Draw {
                        shape: Shape::Ellipse([pts[1][0] as f32, pts[1][1] as f32, 4.0, 4.0]),
                        fill: *color,
                        stroke: 0,
                        width: 0.0,
                    });
                }
                PeerDraftBuf::Marquee { marquee, paths, fill, stroke } => {
                    if let Some(shape) = marquee_shape(&cam, marquee, paths) {
                        draws.push(Draw { shape, fill: *fill, stroke: *stroke, width: 1.5 });
                    }
                }
                PeerDraftBuf::GhostBox { rect, fill, stroke } => {
                    draws.push(Draw { shape: Shape::Rect(*rect), fill: *fill, stroke: *stroke, width: 1.5 });
                }
                PeerDraftBuf::Stroke { .. } => {}
            }
        }
        f.node(&Node { id: SELECTION, parent: ROOT, kind: 1, visible: !draws.is_empty(), z: 2., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
        if !draws.is_empty() {
            f.graphics(SELECTION, &draws);
        }
    }
    /// Camera, grid, sheet and selection only (desktop `send_view`).
    pub fn view(&mut self, core: &Core) -> Vec<u8> { let mut f = self.frame(core); self.view_parts(core, &mut f); f.finish() }
    /// Every item from scratch (desktop `send_all`). `None` when a visible board has no document, as before.
    pub fn all(&mut self, core: &Core) -> Option<Vec<u8>> {
        let mut f = self.frame(core);
        if !core.board_visible() {
            f.reset();
            f.node(&Node { id: GRID, parent: ROOT, kind: 4, visible: false, z: -3., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
            self.view_parts(core, &mut f);
            self.rendered_ids.clear();
            self.content_hashes.borrow_mut().clear();
            return Some(f.finish());
        }
        let style = core.canvas_style();
        let Some(board) = core.board() else { return None };
        let items = board.items();
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        f.reset();
        // In Studio the grid lies under the sheet, so its dots only show outside the board.
        // The overlay window and a slideshow show no grid.
        let overlay = core.modes().overlay || core.modes().slideshow.is_some();
        f.node(&Node { id: GRID, parent: ROOT, kind: 4, visible: !overlay && style.grid_style.is_some(), z: -3., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
        self.view_parts(core, &mut f);
        let mut hashes = self.content_hashes.borrow_mut();
        hashes.clear();
        let zoom = core.camera().zoom;
        for (index, item) in items.iter().enumerate() {
            let item = &*resolve_item(core, item, zoom);
            let hide = hidden_text(&item.id);
            let cropping = core.cropping() && core.selection().contains(&item.id);
            board::place(&mut f, index, item, core.modes().shows(item) && !hidden_editing_table(core, item), cropping);
            board::content(&mut f, index, item, hide, cropping, style);
            if self.light_moves {
                let fp = content_fingerprint(item, hide, cropping, style);
                hashes.insert(item.id.clone(), (index, fp));
            }
        }
        drop(hashes);
        self.rendered_ids = ids;
        Some(f.finish())
    }
    /// The listed items plus the view parts (desktop `send_items`).
    pub fn items(&mut self, core: &Core, ids: &[String]) -> Vec<u8> {
        self.extent.set(None);
        let style = core.canvas_style();
        let mut f = self.frame(core);
        if let Some(board) = core.board() {
            let mut hashes = self.light_moves.then(|| self.content_hashes.borrow_mut());
            let zoom = core.camera().zoom;
            for id in ids {
                if let (Some(index), Some(item)) = (board.index_of(id), board.get(id)) {
                    let item = &*resolve_item(core, item, zoom);
                    let hide = hidden_text(id);
                    let cropping = core.cropping() && core.selection().contains(id);
                    board::place(&mut f, index, item, core.modes().shows(item) && !hidden_editing_table(core, item), cropping);
                    if let Some(hashes) = hashes.as_deref_mut() {
                        let fp = content_fingerprint(item, hide, cropping, style);
                        if hashes.get(id) != Some(&(index, fp)) {
                            board::content(&mut f, index, item, hide, cropping, style);
                            hashes.insert(id.clone(), (index, fp));
                        }
                    } else {
                        board::content(&mut f, index, item, hide, cropping, style);
                    }
                }
            }
        }
        self.view_parts(core, &mut f);
        f.finish()
    }
    /// Whether the board's item order differs from what the last full frame drew.
    pub fn ids_changed(&self, core: &Core) -> bool {
        let Some(board) = core.board() else { return !self.rendered_ids.is_empty() };
        let items = board.items();
        items.len() != self.rendered_ids.len()
            || items.iter().zip(&self.rendered_ids).any(|(item, id)| item.id != *id)
    }
}

/// Append resize handles, an explicit rotate handle + stem, and an optional parametric shape handle dot to `draws`.
pub(crate) fn push_selection_handles<'a>(
    draws: &mut Vec<Draw<'a>>,
    ov: &SelectionOverlay,
    rot_stem: Option<&'a [[f64; 2]]>,
    param_handle: Option<[f64; 2]>,
    metrics: HandleMetrics,
    handle_fill: u32,
    accent: u32,
) {
    let size = metrics.drawn_size;
    let half = size / 2.0;
    for pt in &ov.handles {
        let r = [pt[0] as f32 - half, pt[1] as f32 - half, size, size];
        draws.push(Draw {
            shape: Shape::Round(r, 2.),
            fill: handle_fill,
            stroke: accent,
            width: 1.5,
        });
    }
    if let Some(rot) = ov.rotate_handle {
        if let Some(stem) = rot_stem {
            draws.push(Draw {
                shape: Shape::Path(stem),
                fill: 0,
                stroke: accent,
                width: 1.5,
            });
        }
        draws.push(Draw {
            shape: Shape::Ellipse([rot[0] as f32, rot[1] as f32, half, half]),
            fill: handle_fill,
            stroke: accent,
            width: 1.5,
        });
    }
    if let Some(pt) = param_handle {
        draws.push(Draw {
            shape: Shape::Ellipse([pt[0] as f32, pt[1] as f32, half, half]),
            fill: 0xf59e_0bff,
            stroke: 0xffff_ffff,
            width: 1.5,
        });
    }
}

/// Deterministic 128-bit fingerprint of every input that affects `board::content` for an item.
///
/// Includes `width`, `height`, `crop`, and `text_scale` (as well as style, text, table, points,
/// heads, asset, flags, and `CanvasStyle` theme bits) so resizes and content edits always re-emit
/// `board::content`, while pure position/rotation/flip/z/opacity updates emit `board::place` only.
fn content_fingerprint(
    i: &Item,
    hide_text: bool,
    cropping: bool,
    style: ref_core::CanvasStyle,
) -> [u64; 2] {
    let mut h1 = DefaultHasher::new();
    let mut h2 = Fnv1a::new();
    hash_content(i, hide_text, cropping, style, &mut h1);
    hash_content(i, hide_text, cropping, style, &mut h2);
    [h1.finish(), h2.finish()]
}

fn hash_f64<H: Hasher>(v: f64, h: &mut H) {
    let bits = if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() };
    bits.hash(h);
}

fn hash_kind<H: Hasher>(k: Kind, h: &mut H) {
    let tag: u8 = match k {
        Kind::Rectangle => 0,
        Kind::Ellipse => 1,
        Kind::Path => 2,
        Kind::Connector => 3,
        Kind::Text => 4,
        Kind::Note => 5,
        Kind::Image => 6,
        Kind::Gif => 7,
        Kind::Video => 8,
        Kind::Embed => 9,
        Kind::Frame => 10,
        Kind::Page => 11,
        Kind::Swatch => 12,
        Kind::Chip => 13,
        Kind::Sticker => 14,
        Kind::Table => 15,
    };
    tag.hash(h);
}

fn hash_line_end<H: Hasher>(end: Option<LineEnd>, h: &mut H) {
    let tag: u8 = match end {
        None => 0,
        Some(LineEnd::None) => 1,
        Some(LineEnd::Arrow) => 2,
        Some(LineEnd::Dot) => 3,
        Some(LineEnd::Bar) => 4,
    };
    tag.hash(h);
}

fn hash_stroke_style<H: Hasher>(style: StrokeStyle, h: &mut H) {
    let tag: u8 = match style {
        StrokeStyle::Solid => 0,
        StrokeStyle::Dashed => 1,
        StrokeStyle::Dotted => 2,
        StrokeStyle::Sketchy => 3,
    };
    tag.hash(h);
}

fn hash_shape_kind<H: Hasher>(shape: Option<ShapeKind>, h: &mut H) {
    let tag: u8 = match shape {
        None => 0,
        Some(ShapeKind::Rectangle) => 1,
        Some(ShapeKind::RoundedRect) => 2,
        Some(ShapeKind::Ellipse) => 3,
        Some(ShapeKind::SpeechBubble) => 4,
        Some(ShapeKind::Star) => 5,
        Some(ShapeKind::Polygon) => 6,
    };
    tag.hash(h);
}

fn hash_text_format<H: Hasher>(fmt: Option<&TextFormat>, h: &mut H) {
    let Some(f) = fmt else {
        0u8.hash(h);
        return;
    };
    1u8.hash(h);
    f.runs.len().hash(h);
    for r in &f.runs {
        r.len.hash(h);
        hash_f64(r.size, h);
        r.color.hash(h);
        r.bold.hash(h);
        r.italic.hash(h);
        r.underline.hash(h);
        r.strike.hash(h);
        r.font.hash(h);
        r.weight.hash(h);
        hash_f64(r.spacing, h);
        r.highlight.hash(h);
    }
    f.paras.len().hash(h);
    for p in &f.paras {
        p.align.hash(h);
        hash_f64(p.top, h);
        hash_f64(p.bottom, h);
        hash_f64(p.indent, h);
        hash_f64(p.line_height, h);
    }
    hash_f64(f.padding[0], h);
    hash_f64(f.padding[1], h);
}

fn hash_table<H: Hasher>(table: Option<&Table>, h: &mut H) {
    let Some(t) = table else {
        0u8.hash(h);
        return;
    };
    1u8.hash(h);
    t.columns.len().hash(h);
    for &c in &t.columns { hash_f64(c, h); }
    t.heights.len().hash(h);
    for &r in &t.heights { hash_f64(r, h); }
    t.rows.len().hash(h);
    for row in &t.rows {
        row.len().hash(h);
        for cell in row {
            cell.text.hash(h);
            cell.fill.hash(h);
        }
    }
    t.header_row.hash(h);
    t.header_col.hash(h);
}

fn hash_content<H: Hasher>(
    i: &Item,
    hide_text: bool,
    cropping: bool,
    style: ref_core::CanvasStyle,
    h: &mut H,
) {
    hash_kind(i.kind, h);
    hash_f64(i.width, h);
    hash_f64(i.height, h);
    i.asset.hash(h);
    match i.crop {
        None => 0u8.hash(h),
        Some(c) => {
            1u8.hash(h);
            for v in c { hash_f64(v, h); }
        }
    }
    i.nearest.hash(h);
    i.grayscale.hash(h);
    i.rounded.hash(h);
    i.highlighter.hash(h);
    i.pressures.hash(h);
    i.crop_shape.hash(h);
    let adjust = i.adjust.filter(|adjust| !adjust.is_identity());
    adjust.is_some().hash(h);
    if let Some(adjust) = adjust {
        for value in adjust.parameters() { hash_f64(f64::from(value), h); }
    }
    match &i.crop_mask {
        None => 0u8.hash(h),
        Some(mask) => {
            1u8.hash(h);
            mask.len().hash(h);
            for point in mask { hash_f64(point[0], h); hash_f64(point[1], h); }
        }
    }
    i.shadow.hash(h);
    i.compact.hash(h);
    i.keep_screen_size.hash(h);
    i.fill.hash(h);
    i.stroke.hash(h);
    hash_f64(i.stroke_width, h);
    hash_stroke_style(i.stroke_style, h);
    hash_shape_kind(i.shape, h);
    match i.corner_radius {
        None => 0u8.hash(h),
        Some(v) => {
            1u8.hash(h);
            hash_f64(v, h);
        }
    }
    i.shape_points.hash(h);
    match i.shape_ratio {
        None => 0u8.hash(h),
        Some(v) => {
            1u8.hash(h);
            hash_f64(v, h);
        }
    }
    match i.tail {
        None => 0u8.hash(h),
        Some([tx, ty]) => {
            1u8.hash(h);
            hash_f64(tx, h);
            hash_f64(ty, h);
        }
    }
    i.text_color.hash(h);
    hash_f64(i.text_scale, h);
    match i.text_box {
        None => 0u8.hash(h),
        Some([w, ht]) => {
            1u8.hash(h);
            hash_f64(w, h);
            hash_f64(ht, h);
        }
    }
    i.text.hash(h);
    hash_f64(i.font_size, h);
    i.name.hash(h);
    i.sticker.hash(h);
    i.points.len().hash(h);
    for p in &i.points {
        hash_f64(p[0], h);
        hash_f64(p[1], h);
    }
    hash_line_end(i.start_head, h);
    hash_line_end(i.end_head, h);
    hash_text_format(i.text_format.as_ref(), h);
    hash_table(i.table.as_ref(), h);
    match &i.table_style {
        None => 0u8.hash(h),
        Some(st) => {
            1u8.hash(h);
            st.header.hash(h);
            st.band1.hash(h);
            st.band2.hash(h);
            st.footer.hash(h);
            st.border.hash(h);
            st.footer_row.hash(h);
        }
    }
    hide_text.hash(h);
    cropping.hash(h);
    style.light_ui.hash(h);
    style.dark_canvas.hash(h);
}

struct Fnv1a(u64);
impl Fnv1a {
    fn new() -> Self { Self(0xcbf2_9ce4_8422_2325) }
}
impl Hasher for Fnv1a {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_adjust_invalidates_retained_content() {
        let mut item = ref_core::tool::place(ref_core::tool::Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        item.kind = Kind::Image;
        let style = ref_core::CanvasStyle {
            void_color: 0, sheet_fill: 0, sheet_edge: 0, grid_style: None,
            dark_canvas: false, light_ui: true,
        };
        let plain = content_fingerprint(&item, false, false, style);
        item.adjust = Some(ref_editor::ImageAdjust { tint: 0.25, ..Default::default() });
        let adjusted = content_fingerprint(&item, false, false, style);
        assert_ne!(adjusted, plain);
        item.adjust.as_mut().unwrap().tint = 0.5;
        assert_ne!(content_fingerprint(&item, false, false, style), adjusted);
        item.adjust = Some(Default::default());
        assert_eq!(content_fingerprint(&item, false, false, style), plain);
    }

    #[test]
    fn markup_render_lasso_and_rotated_rect_encode_the_closing_edge() {
        use ref_canvas::protocol::{Content, Geometry, Op, decode};

        let cam = Camera { x: 20., y: 10., zoom: 2., flip_x: true };
        let mut frame = Frame::new(1, 400., 300., 1., 0, false);
        for points in [
            vec![[0., 0.], [10., 0.], [5., 10.]],
            vec![[10., 0.], [20., 10.], [10., 20.], [0., 10.]],
        ] {
            let outline = Marquee::Lasso(points);
            let paths = marquee_subpaths(&cam, &outline);
            let shape = marquee_shape(&cam, &outline, &paths).unwrap();
            frame.graphics(SELECTION, &[Draw { shape, fill: 0, stroke: u32::MAX, width: 1.5 }]);
        }
        let decoded = decode(&frame.finish()).unwrap();
        for (op, count) in decoded.ops.iter().zip([3, 4]) {
            let Op::Content(SELECTION, Content::Graphics(draws)) = op else { panic!("expected selection"); };
            let Geometry::Path { paths, .. } = &draws[0].geometry else { panic!("expected outline"); };
            assert!(paths[0].closed);
            assert_eq!(paths[0].points.len(), count);
        }
    }

    #[test]
    fn markup_render_ellipse_outline_rotates_before_camera_projection() {
        let cam = Camera { x: 40., y: 10., zoom: 2., flip_x: true };
        let outline = Marquee::Ellipse { center: [10., 20.], radii: [8., 3.], rotation: 90. };
        let paths = marquee_subpaths(&cam, &outline);
        assert!(matches!(marquee_shape(&cam, &outline, &paths), Some(Shape::Paths(_))));
        assert!(paths[0].0);
        let points = &paths[0].1;
        for ([x, y], [ex, ey]) in [points[0], points[points.len() / 4]].into_iter().zip([[20., 66.], [26., 50.]]) {
            assert!((x - ex).abs() < 1e-9 && (y - ey).abs() < 1e-9, "{x}, {y}");
        }
    }

    #[test]
    fn coarse_handle_metrics_draws_larger_handles_and_rotate_handle() {
        let ov = SelectionOverlay {
            corners: [[100., 100.], [300., 100.], [300., 220.], [100., 220.]],
            handles: vec![
                [100., 100.], [200., 100.], [300., 100.], [300., 160.],
                [300., 220.], [200., 220.], [100., 220.], [100., 160.],
            ],
            rotate_zones: Vec::new(),
            rotate_handle: Some([200., 72.]),
            screen_box: [100., 100., 200., 120.],
            dimensions: None,
            caption: None,
        };
        let coarse = HandleMetrics {
            hit_radius: 22.0,
            edge_hit_radius: 22.0,
            drawn_size: 12.0,
            rotate_handle: true,
            rotate_offset: 28.0,
        };
        let stem = [ov.handles[1], ov.rotate_handle.unwrap()];
        let mut draws = Vec::new();
        push_selection_handles(&mut draws, &ov, Some(&stem), None, coarse, 0x1b19_17ff, 0x7c9c_ffff);
        // 8 square handles + 1 stem path + 1 circular rotate handle = 10 draws.
        assert_eq!(draws.len(), 10);
        match draws[0].shape {
            Shape::Round(r, radius) => {
                assert_eq!(r, [94.0, 94.0, 12.0, 12.0]);
                assert_eq!(radius, 2.0);
            }
            _ => panic!("expected rounded square handle"),
        }
        assert!(matches!(draws[8].shape, Shape::Path(pts) if pts == &stem));
        match draws[9].shape {
            Shape::Ellipse(e) => assert_eq!(e, [200.0, 72.0, 6.0, 6.0]),
            _ => panic!("expected circular rotate handle"),
        }

        // Encode into a real frame and verify ref_canvas::protocol::decode accepts it.
        let mut f = Frame::new(1, 1280., 800., 2., 0x1715_13ff, true);
        f.node(&Node { id: SELECTION, parent: ROOT, kind: 1, visible: true, z: 2., order: 0, m: [1., 0., 0., 1., 0., 0.], alpha: 1. });
        f.graphics(SELECTION, &draws);
        let bytes = f.finish();
        let decoded = ref_canvas::protocol::decode(&bytes).expect("valid coarse-handle frame");
        assert_eq!(decoded.ops.len(), 2);
    }

    #[test]
    fn selection_frame_of_a_highlighter_covers_its_ink() {
        use ref_canvas::protocol::{Content, Geometry, Op, decode};
        use ref_core::{
            Event,
            doc::Board,
            gesture::{Button, Pointer},
            tool::{Tool, place},
        };

        let mut highlighter = place(Tool::Draw, [0., 0.], 1., 0).unwrap();
        highlighter.id = "h1".into();
        highlighter.x = 100.;
        highlighter.y = 100.;
        highlighter.width = 300.;
        highlighter.height = 1.;
        highlighter.points = vec![[0., 0.], [300., 0.]];
        highlighter.stroke = "#ffd64f".into();
        highlighter.stroke_width = 22.;
        highlighter.highlighter = true;

        let mut core = Core::new(Box::new(MemStore::default()), 1);
        core.dispatch(Event::Open(Board::from_items("B", vec![highlighter], 1).unwrap()), &Default::default());
        let p = |at| Pointer {
            at,
            button: Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false,
            pressure: None,
        };
        core.dispatch(Event::PointerDown(p([250., 100.])), &Default::default());
        core.dispatch(Event::PointerUp(p([250., 100.])), &Default::default());
        assert_eq!(core.selection().len(), 1);
        assert_eq!(core.selection()[0], "h1");

        let mut sb = SceneBuilder::new([1280., 800.], 1.);
        let frame = decode(&sb.view(&core)).unwrap();
        let rects: Vec<[f32; 4]> = frame
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Content(SELECTION, Content::Graphics(draws)) => Some(
                    draws
                        .iter()
                        .filter_map(|d| match d.geometry {
                            Geometry::Rect(r) => Some(r),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect();
        // The frame is the 23-unit inked box, not the 1-unit centreline box; the two end handles
        // sit on its centre line instead of collapsing into top/middle/bottom.
        assert!(rects.iter().any(|r| (r[0] - 89.).abs() < 0.01 && (r[1] - 89.).abs() < 0.01
            && (r[2] - 322.).abs() < 0.01 && (r[3] - 23.).abs() < 0.01), "{rects:?}");
        let handles: Vec<[f32; 4]> = frame
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Content(SELECTION, Content::Graphics(draws)) => Some(
                    draws
                        .iter()
                        .filter_map(|d| match d.geometry {
                            Geometry::RoundRect(r, _) => Some(r),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(handles.len(), 2, "only the two end handles on a thin ink box: {handles:?}");
    }

    #[test]
    fn moving_strokes_keep_their_ink_inside_the_drag_ring() {
        use crate::overlay::Part;
        use ref_canvas::{protocol::{Content, Geometry, decode}, scene::Scene};
        use ref_core::{Event, doc::Board, gesture::{Button, Pointer}, tool::{Tool, place}};

        for (highlighter, width, pressures) in [
            (false, 4., None),
            (false, 12., Some(vec![128, 255, 128])),
            (true, 22., None),
        ] {
            let mut stroke = place(Tool::Draw, [0., 0.], 1., 0).unwrap();
            stroke.id = "ink".into();
            stroke.x = 100.;
            stroke.y = 100.;
            stroke.width = 300.;
            stroke.height = 1.;
            stroke.points = vec![[0., 0.], [150., 0.], [300., 0.]];
            stroke.stroke = "#b05019".into();
            stroke.stroke_width = width;
            stroke.pressures = pressures;
            stroke.highlighter = highlighter;

            let mut core = Core::new(Box::new(MemStore::default()), 1);
            let state = Default::default();
            core.dispatch(Event::Open(Board::from_items("B", vec![stroke], 1).unwrap()), &state);
            let pointer = |at| Pointer {
                at, button: Button::Left, shift: false, alt: false, cmd: false,
                ctrl: false, clicks: 1, space: false, pressure: None,
            };
            let start = [250., 100.];
            let end = [282., 160.];
            core.dispatch(Event::PointerDown(pointer(start)), &state);
            core.dispatch(Event::PointerUp(pointer(start)), &state);

            // Desktop re-sends the graphics. The web's transform-only frame retains them.
            let mut builder = SceneBuilder::new([800., 600.], 1.).with_light_moves(highlighter);
            let mut scene = Scene::default();
            scene.apply(decode(&builder.all(&core).unwrap()).unwrap()).unwrap();
            let ids = ["ink".to_owned()];
            let id = builder.node_id_for_item(&ids[0]).unwrap();
            let original = scene.nodes[&id].content.clone();
            let Content::Graphics(draws) = &original else { panic!("expected stroke graphics"); };
            let Some(draw) = draws.first() else { panic!("expected ink"); };
            match &draw.geometry {
                Geometry::Path { .. } => assert_eq!(draw.stroke_width, width as f32),
                Geometry::WindingPath(paths) => assert!(!paths.is_empty()),
                _ => panic!("expected stroked path or ink contour"),
            }

            core.dispatch(Event::PointerDown(pointer(start)), &state);
            core.dispatch(Event::PointerMove(pointer(end)), &state);
            scene.apply(decode(&builder.items(&core, &ids)).unwrap()).unwrap();
            let preview = &scene.nodes[&id];
            assert_eq!(preview.content, original);
            assert_eq!(preview.node.transform.0, [1., 0., 0., 1., 132., 160.]);
            let preview_node = preview.node.clone();

            let overlay = builder.overlay(&core);
            let Some(Part::Rect { rect, stroke_width, .. }) = overlay.parts.iter().find(
                |part| matches!(part, Part::Rect { key, .. } if key == "drag-active"),
            ) else { panic!("expected active drag ring"); };
            // The overlay border is drawn inside its box. Its inner edges must clear the ink.
            let half_width = width as f32 / 2.;
            assert!(rect[1] + stroke_width <= 160. - half_width, "top border crosses the ink: {rect:?}");
            assert!(rect[1] + rect[3] - stroke_width >= 160. + half_width, "bottom border crosses the ink: {rect:?}");

            core.dispatch(Event::PointerUp(pointer(end)), &state);
            scene.apply(decode(&builder.items(&core, &ids)).unwrap()).unwrap();
            assert_eq!(scene.nodes[&id].node, preview_node);
            assert_eq!(scene.nodes[&id].content, original);
        }
    }

    #[derive(Default)]
    struct MemStore(std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>>);
    impl ref_core::Store for MemStore {
        fn read(&self, path: &str) -> Option<Vec<u8>> { self.0.borrow().get(path).cloned() }
        fn write(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(path.into(), data.to_vec());
            Ok(())
        }
        fn remove(&self, path: &str) -> std::io::Result<()> {
            self.0.borrow_mut().remove(path);
            Ok(())
        }
    }

    fn fixed_device(seed: u8) -> Box<dyn ref_core::Device> {
        use ed25519_dalek::{Signer, SigningKey};
        struct FixedDevice(SigningKey);
        impl ref_core::Device for FixedDevice {
            fn node_id(&self) -> String {
                self.0.verifying_key().to_bytes().iter().map(|b| format!("{b:02x}")).collect()
            }
            fn sign(&self, message: &[u8]) -> String {
                self.0.sign(message).to_bytes().iter().map(|b| format!("{b:02x}")).collect()
            }
            fn now_ms(&self) -> u64 { 1_700_000_000_000 }
        }
        Box::new(FixedDevice(SigningKey::from_bytes(&[seed; 32])))
    }

    #[test]
    fn scene_renders_clipped_bound_connectors_hover_ring_and_legacy_unbound() {
        use ref_canvas::protocol::{Content, Geometry, Op, decode};
        use ref_core::{Event, doc::Board, gesture::{Button, Pointer}, tool::{Tool, place}};

        let mut a = place(Tool::Rectangle, [100., 50.], 1., 0).unwrap();
        a.id = "a".into();
        a.x = 0.; a.y = 0.; a.width = 200.; a.height = 100.; a.stroke_width = 0.;
        let mut b = place(Tool::Rectangle, [500., 50.], 1., 0).unwrap();
        b.id = "b".into();
        b.x = 400.; b.y = 0.; b.width = 200.; b.height = 100.; b.stroke_width = 0.;
        // Old-board bound connector saved centre-to-centre, plus legacy unbound connector.
        let mut bound = place(Tool::Connector, [0., 0.], 1., 0).unwrap();
        bound.id = "c_bound".into();
        bound.x = 100.; bound.y = 50.; bound.width = 400.; bound.height = 1.;
        bound.points = vec![[0., 0.], [400., 0.]];
        bound.start_binding = Some("a".into());
        bound.end_binding = Some("b".into());
        let mut legacy = place(Tool::Connector, [0., 0.], 1., 0).unwrap();
        legacy.id = "c_legacy".into();
        legacy.x = 20.; legacy.y = 220.; legacy.width = 80.; legacy.height = 1.;
        legacy.points = vec![[0., 0.], [80., 0.]];

        let mut core = Core::new(Box::new(MemStore::default()), 1);
        core.dispatch(Event::Open(Board::from_items("B", vec![a, b, bound, legacy], 1).unwrap()), &Default::default());
        let mut sb = SceneBuilder::new([1280., 800.], 1.);
        let bytes = sb.all(&core).unwrap();
        let decoded = decode(&bytes).unwrap();
        let bound_nid = sb.node_id_for_item("c_bound").unwrap();
        let legacy_nid = sb.node_id_for_item("c_legacy").unwrap();

        // Bound connector is translated to x=204 with local span 192 (clipped 4px outside a & b).
        let bound_tx = decoded.ops.iter().find_map(|op| match op {
            Op::Node(n) if n.id == bound_nid => Some(n.transform.0[4]),
            _ => None,
        }).unwrap();
        assert!((bound_tx - 204.).abs() < 1e-4, "bound_tx={bound_tx}");
        // Legacy unbound connector still renders at its stored coordinates.
        let legacy_tx = decoded.ops.iter().find_map(|op| match op {
            Op::Node(n) if n.id == legacy_nid => Some(n.transform.0[4]),
            _ => None,
        }).unwrap();
        assert!((legacy_tx - 20.).abs() < 1e-4, "legacy_tx={legacy_tx}");

        // While dragging Connector tool over `b`, SELECTION layer draws the hover highlight ring.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(ref_core::action::Action::Tool(Tool::Connector)), &state);
        let p = |at| Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, pressure: None };
        core.dispatch(Event::PointerDown(p([100., 50.])), &Default::default());
        core.dispatch(Event::PointerMove(p([500., 50.])), &Default::default());
        assert_eq!(core.connector_hover_target(), Some("b"));
        let hover_frame = decode(&sb.view(&core)).unwrap();
        let has_hover_path = hover_frame.ops.iter().any(|op| matches!(
            op,
            Op::Content(SELECTION, Content::Graphics(draws)) if draws.iter().any(|d| matches!(d.geometry, Geometry::Path { .. }))
        ));
        assert!(has_hover_path, "hover target ring drawn in SELECTION layer");
    }

    #[test]
    fn scene_renders_remote_peer_live_preview_and_ephemeral_drafts() {
        use ref_canvas::protocol::{Content, Geometry, Op, decode};
        use ref_core::{
            Event, fixtures,
            live::{LiveDraft, LiveMarquee, LivePresence, LivePreview, encode},
            net,
        };

        let mut core = Core::new(Box::new(MemStore::default()), 1);
        core.set_device(fixed_device(7));
        fixtures::open_board(&mut core);
        fixtures::peers(&mut core, &[]);
        let board_id = core.board_id().unwrap().to_owned();
        let peer_node = "1b2e1d7a0c4f8e11".to_owned();
        let item_a = core.board().unwrap().get("plate-2").unwrap().clone();
        let orig_x = item_a.x;
        let orig_y = item_a.y;
        let orig_screen = core.screen_rect(&item_a);
        // Click plate-2 so selection overlay (`selection_box`, `sel-dims`) tracks it while remote peer drags it.
        let click_at = [orig_screen[0] + orig_screen[2] * 0.5, orig_screen[1] + orig_screen[3] * 0.5];
        let p = ref_core::gesture::Pointer {
            at: click_at,
            button: ref_core::gesture::Button::Left,
            shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, pressure: None,
        };
        core.dispatch(Event::PointerDown(p), &Default::default());
        core.dispatch(Event::PointerUp(p), &Default::default());
        assert_eq!(core.selection(), ["plate-2"]);
        let orig_ov = crate::overlay::overlay_with(&core, Some([1280., 800.]), None, false);
        let orig_box = orig_ov.selection_box.unwrap();

        let mut sb = SceneBuilder::new([1280., 800.], 1.);
        let _ = sb.all(&core).unwrap();
        let nid = sb.node_id_for_item("plate-2").unwrap();

        // Peer sends live Move + Stroke draft -> SceneBuilder::items renders item `plate-2` at shifted position
        // and draws the peer's stroke polyline into SELECTION.
        let payload = encode(&LivePresence {
            preview: Some(LivePreview::Move {
                ids: vec!["plate-2".into()],
                delta: [80., 45.],
                base_first: [orig_x, orig_y],
            }),
            draft: Some(LiveDraft::Stroke {
                points: vec![[10., 10.], [60., 30.], [90., 70.]],
                width: 4.0,
                highlighter: false,
            }),
        });
        let fx = core.dispatch(
            Event::Net(net::In::Presence {
                board: board_id.clone(),
                node: peer_node.clone(),
                presence: net::Presence { live: payload, ..Default::default() },
            }),
            &Default::default(),
        );
        let changed = fx.iter().find_map(|e| match e {
            ref_core::Effect::Items { changed, .. } => Some(changed.clone()),
            _ => None,
        }).expect("remote preview triggers Effect::Items");
        assert!(changed.contains(&"plate-2".to_owned()));

        let moved_frame = decode(&sb.items(&core, &changed)).unwrap();
        let moved_tx = moved_frame.ops.iter().find_map(|op| match op {
            Op::Node(n) if n.id == nid => Some([n.transform.0[4], n.transform.0[5]]),
            _ => None,
        }).expect("item node updated");
        assert!((moved_tx[0] - (orig_x + 80.)).abs() < 1e-3 && (moved_tx[1] - (orig_y + 45.)).abs() < 1e-3);
        assert!(moved_frame.ops.iter().any(|op| matches!(
            op,
            Op::Content(SELECTION, Content::Graphics(draws)) if draws.iter().any(|d| matches!(d.geometry, Geometry::Path { .. }))
        )), "peer stroke draft drawn in SELECTION");
        // Selection overlay (`selection_box` and `sel-dims` / captions) follows the remote preview geometry.
        let moved_ov = crate::overlay::overlay_with(&core, Some([1280., 800.]), None, false);
        let moved_box = moved_ov.selection_box.unwrap();
        let expected_dx = (80.0 * core.camera().zoom) as f32;
        let expected_dy = (45.0 * core.camera().zoom) as f32;
        assert!(
            (moved_box[0] - (orig_box[0] + expected_dx)).abs() < 2.0
                && (moved_box[1] - (orig_box[1] + expected_dy)).abs() < 2.0,
            "overlay selection_box must follow remote preview: orig={orig_box:?} moved={moved_box:?}"
        );

        // Peer switches to Crop ellipse draft + clears item preview -> item snaps back & ellipse drawn.
        let crop_payload = encode(&LivePresence {
            preview: None,
            draft: Some(LiveDraft::Crop(LiveMarquee::Ellipse {
                center: [200., 200.],
                radii: [50., 30.],
                rotation: 0.0,
            })),
        });
        let fx2 = core.dispatch(
            Event::Net(net::In::Presence {
                board: board_id,
                node: peer_node,
                presence: net::Presence { live: crop_payload, ..Default::default() },
            }),
            &Default::default(),
        );
        let changed2 = fx2.iter().find_map(|e| match e {
            ref_core::Effect::Items { changed, .. } => Some(changed.clone()),
            _ => None,
        }).expect("cleared preview triggers Effect::Items to snap back");
        let reverted = decode(&sb.items(&core, &changed2)).unwrap();
        let rev_tx = reverted.ops.iter().find_map(|op| match op {
            Op::Node(n) if n.id == nid => Some([n.transform.0[4], n.transform.0[5]]),
            _ => None,
        }).unwrap();
        assert!((rev_tx[0] - orig_x).abs() < 1e-3 && (rev_tx[1] - orig_y).abs() < 1e-3);
        assert!(reverted.ops.iter().any(|op| matches!(
            op,
            Op::Content(SELECTION, Content::Graphics(draws)) if draws.iter().any(|d| matches!(d.geometry, Geometry::Ellipse { .. }))
        )), "peer crop ellipse draft drawn in SELECTION");
    }
}

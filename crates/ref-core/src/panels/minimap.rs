//! Bottom-right board navigator minimap: content overview, viewport frame, and click/drag panning.
use crate::camera::{self, Camera};
use crate::color;
use crate::gesture;
use crate::modes;
use crate::sync;
use crate::ui::{Node, Value, Widget};
use crate::{Core, Effect};
use ref_editor::{Kind, Node as BoardNode};
use serde::{Deserialize, Serialize};

/// Logical width of the minimap panel in pixels.
pub const WIDTH: f32 = 200.0;
/// Logical height of the minimap panel in pixels.
pub const HEIGHT: f32 = 140.0;
/// Inner padding around projected board content in logical pixels.
pub const PAD: f32 = 8.0;

/// Content-to-minimap linear projection keeping the board's aspect ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mapping {
    /// Content bounds in world coordinates `[x0, y0, x1, y1]`.
    pub content: [f64; 4],
    /// Uniform world-to-minimap pixel scale factor.
    pub scale: f64,
    /// Minimap X origin of `content[0]` in logical pixels.
    pub ox: f64,
    /// Minimap Y origin of `content[1]` in logical pixels.
    pub oy: f64,
}

impl Mapping {
    /// Compute the aspect-preserving mapping from world content bounds into `WIDTH x HEIGHT`.
    pub fn from_content(content: [f64; 4]) -> Option<Self> {
        let cw = content[2] - content[0];
        let ch = content[3] - content[1];
        if !cw.is_finite() || !ch.is_finite() || cw <= 0.0 || ch <= 0.0 {
            return None;
        }
        let inner_w = f64::from(WIDTH - PAD * 2.0).max(1.0);
        let inner_h = f64::from(HEIGHT - PAD * 2.0).max(1.0);
        let scale = (inner_w / cw).min(inner_h / ch);
        let ox = f64::from(PAD) + (inner_w - cw * scale) / 2.0;
        let oy = f64::from(PAD) + (inner_h - ch * scale) / 2.0;
        Some(Self { content, scale, ox, oy })
    }

    /// Project a world point to minimap logical pixels.
    pub fn world_to_minimap(&self, world: [f64; 2]) -> [f64; 2] {
        [
            self.ox + (world[0] - self.content[0]) * self.scale,
            self.oy + (world[1] - self.content[1]) * self.scale,
        ]
    }

    /// Project a world point to normalized `0..1` coordinates over `WIDTH x HEIGHT`.
    pub fn world_to_norm(&self, world: [f64; 2]) -> [f32; 2] {
        let [mx, my] = self.world_to_minimap(world);
        [(mx / f64::from(WIDTH)) as f32, (my / f64::from(HEIGHT)) as f32]
    }

    /// Convert a minimap logical pixel coordinate back to world space.
    pub fn minimap_to_world(&self, point: [f64; 2]) -> [f64; 2] {
        [
            self.content[0] + (point[0] - self.ox) / self.scale,
            self.content[1] + (point[1] - self.oy) / self.scale,
        ]
    }

    /// Convert a normalized `0..1` minimap pointer position back to world space.
    pub fn norm_to_world(&self, nx: f32, ny: f32) -> [f64; 2] {
        let mx = f64::from(color::clamp_unit(nx)) * f64::from(WIDTH);
        let my = f64::from(color::clamp_unit(ny)) * f64::from(HEIGHT);
        self.minimap_to_world([mx, my])
    }

    /// Project a camera's visible screen `viewport` (`[x, y, w, h]`) to a minimap rectangle `[x, y, w, h]`.
    pub fn viewport_rect(&self, camera: Camera, viewport: [f64; 4]) -> Option<[f32; 4]> {
        if viewport[2] <= 0.0 || viewport[3] <= 0.0 || !camera.zoom.is_finite() || camera.zoom <= 0.0 {
            return None;
        }
        let a = self.world_to_minimap(camera.to_world([viewport[0], viewport[1]]));
        let b = self.world_to_minimap(camera.to_world([viewport[0] + viewport[2], viewport[1] + viewport[3]]));
        Some([a[0].min(b[0]) as f32, a[1].min(b[1]) as f32, (a[0] - b[0]).abs() as f32, (a[1] - b[1]).abs() as f32])
    }

    /// Return a camera with the same zoom whose viewport centre lands on the world point at `(nx, ny)`.
    pub fn center_camera(&self, camera: Camera, viewport: [f64; 4], nx: f32, ny: f32) -> Option<Camera> {
        if viewport[2] <= 0.0 || viewport[3] <= 0.0 || !camera.zoom.is_finite() || camera.zoom <= 0.0 {
            return None;
        }
        if !nx.is_finite() || !ny.is_finite() {
            return None;
        }
        let world = self.norm_to_world(nx, ny);
        let vc = [viewport[0] + viewport[2] / 2.0, viewport[1] + viewport[3] / 2.0];
        Some(Camera {
            x: vc[0] - world[0] * camera.scale_x(),
            y: vc[1] - world[1] * camera.zoom,
            zoom: camera.zoom,
            flip_x: camera.flip_x,
        })
    }
}

/// One board item projected into minimap logical pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemRect {
    /// `[x, y, w, h]` in minimap logical pixels (`0..WIDTH`, `0..HEIGHT`).
    pub rect: [f32; 4],
    /// Optional `#rrggbb` fill colour; `None` uses the shell's neutral item fill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// Draw as an ellipse/circle (`Kind::Ellipse`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub round: bool,
    /// Draw as a subtle outline container (`Kind::Frame` or `Kind::Page`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outline: bool,
}

/// Complete minimap projection payload carried by `Widget::Custom { kind: "minimap", .. }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    /// Panel width in logical pixels.
    pub width: f32,
    /// Panel height in logical pixels.
    pub height: f32,
    /// Projected visible items in z-order.
    pub items: Vec<ItemRect>,
    /// Projected current viewport rectangle `[x, y, w, h]` in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport: Option<[f32; 4]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct NodeKey {
    rev: ((u64, u64), u64),
    camera: [u64; 3],
    flip_x: bool,
    viewport: [u64; 4],
}

/// Two-level cache: item projections rebuild only on board revision changes; the full node rebuilds
/// only when board items, camera, or viewport change.
#[derive(Default)]
pub(crate) struct Cache {
    items_rev: Option<((u64, u64), u64)>,
    mapping: Option<Mapping>,
    items: Vec<ItemRect>,
    node_key: Option<NodeKey>,
    node: Option<Node>,
}

fn item_fill(core: &Core, item: &BoardNode) -> (Option<String>, bool) {
    match item.kind {
        Kind::Frame | Kind::Page => (None, true),
        Kind::Image | Kind::Gif | Kind::Video => (crate::arrange::media_color(core, item).map(color::format_hex), false),
        Kind::Embed | Kind::Sticker => (None, false),
        Kind::Path | Kind::Connector => (color::parse_hex(&item.stroke).map(color::format_hex), false),
        Kind::Text => (
            item.text_color
                .as_deref()
                .and_then(color::parse_hex)
                .or_else(|| color::parse_hex(&item.fill))
                .map(color::format_hex),
            false,
        ),
        Kind::Swatch | Kind::Note | Kind::Rectangle | Kind::Ellipse | Kind::Chip | Kind::Table => {
            (color::parse_hex(&item.fill).map(color::format_hex), false)
        }
    }
}

fn project_items(core: &Core, board: &crate::doc::Board) -> (Option<Mapping>, Vec<ItemRect>) {
    let visible: Vec<&BoardNode> = board
        .items()
        .into_iter()
        .filter(|n| !n.hidden && n.id != gesture::PREVIEW_CREATE_ID)
        .collect();
    let Some(mapping) = camera::extent(&visible).and_then(Mapping::from_content) else {
        return (None, Vec::new());
    };
    let mut rects = Vec::with_capacity(visible.len());
    for item in visible {
        let (s, c) = item.rotation.to_radians().sin_cos();
        let w = (item.width * c).abs() + (item.height * s).abs();
        let h = (item.width * s).abs() + (item.height * c).abs();
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let x = item.x + (item.width - w) / 2.0;
        let y = item.y + (item.height - h) / 2.0;
        let tl = mapping.world_to_minimap([x, y]);
        let (fill, outline) = item_fill(core, item);
        rects.push(ItemRect {
            rect: [tl[0] as f32, tl[1] as f32, (w * mapping.scale) as f32, (h * mapping.scale) as f32],
            fill,
            round: item.kind == Kind::Ellipse,
            outline,
        });
    }
    (Some(mapping), rects)
}

/// Board revision plus how many image colours are known, so new colours repaint the minimap.
fn items_key(core: &Core, board: &crate::doc::Board) -> ((u64, u64), u64) {
    (board.revision(), core.arrange.dominant_colors.len() as u64)
}

fn refresh_items<'a>(cache: &'a mut Cache, core: &Core, board: &crate::doc::Board) -> Option<Mapping> {
    let rev = items_key(core, board);
    if cache.items_rev != Some(rev) {
        let (mapping, items) = project_items(core, board);
        cache.items_rev = Some(rev);
        cache.mapping = mapping;
        cache.items = items;
    }
    cache.mapping
}

/// Build the minimap panel node, or `None` when disabled or when the board has no visible items.
pub fn build(core: &Core) -> Option<Node> {
    if !modes::setting(core, "minimap") {
        return None;
    }
    let board = core.board.as_ref()?;
    let cam = core.shown_camera();
    let rev = items_key(core, board);
    let key = NodeKey {
        rev,
        camera: [cam.x.to_bits(), cam.y.to_bits(), cam.zoom.to_bits()],
        flip_x: cam.flip_x,
        viewport: core.viewport.map(f64::to_bits),
    };
    let mut cache = core.minimap_cache.borrow_mut();
    if cache.node_key == Some(key) {
        return cache.node.clone();
    }
    let node = refresh_items(&mut cache, core, board).map(|mapping| {
        let model = Model {
            width: WIDTH,
            height: HEIGHT,
            items: cache.items.clone(),
            viewport: mapping.viewport_rect(cam, core.viewport),
        };
        let data = serde_json::to_string(&model).expect("minimap model serializes to JSON");
        Node::leaf("minimap:canvas", Widget::Custom { kind: "minimap".into(), data })
    });
    cache.node_key = Some(key);
    cache.node = node.clone();
    node
}

/// Pan the camera so the viewport centre follows a click or drag inside the minimap.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if id != "minimap:canvas" {
        return Vec::new();
    }
    let Value::Point(nx, ny) = value else {
        return Vec::new();
    };
    if modes::camera_locked(core) || !modes::setting(core, "minimap") {
        return Vec::new();
    }
    let mapping = {
        let Some(board) = core.board.as_ref() else { return Vec::new() };
        let mut cache = core.minimap_cache.borrow_mut();
        refresh_items(&mut cache, core, board)
    };
    let Some(mapping) = mapping else {
        return Vec::new();
    };
    let cam = core.shown_camera();
    let Some(next) = mapping.center_camera(cam, core.viewport, nx, ny) else {
        return Vec::new();
    };
    let settled = core.focus.settle();
    if next == core.camera && !settled {
        return Vec::new();
    }
    sync::stop_following(core);
    core.camera = next;
    let mut effects = vec![Effect::View];
    if let Some(presence) = sync::presence_effect(core) {
        effects.push(presence);
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::doc::Board;
    use crate::tool::{self, Tool};
    use crate::ui::Panel;
    use crate::{Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    fn rect(id: &str, x: f64, y: f64, w: f64, h: f64) -> BoardNode {
        let mut n = tool::place(Tool::Rectangle, [x + w / 2., y + h / 2.], 1., 0).unwrap();
        n.id = id.into();
        n.x = x;
        n.y = y;
        n.width = w;
        n.height = h;
        n
    }

    #[test]
    fn viewport_mapping_and_click_round_trip() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let items = vec![
            rect("a", -400., -200., 300., 200.),
            rect("b", 900., 400., 500., 300.),
        ];
        let viewport = [40., 60., 1200., 760.];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport(viewport), &Default::default());

        // Hidden by default; toggling shows it.
        assert!(core.panel(Panel::Minimap).is_none());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ToggleMinimap), &state);

        // Set a non-trivial camera and inspect the projected viewport rectangle.
        let cam = Camera { x: 180., y: -95., zoom: 0.65, flip_x: false };
        core.set_camera(cam);
        let node = core.panel(Panel::Minimap).unwrap();
        let Widget::Custom { kind, data } = &node.widget else { panic!("expected custom minimap") };
        assert_eq!(kind, "minimap");
        let model: Model = serde_json::from_str(data).unwrap();
        assert_eq!(model.items.len(), 2);

        let content = camera::extent(&core.board().unwrap().items()).unwrap();
        let mapping = Mapping::from_content(content).unwrap();
        let vp = model.viewport.unwrap();
        let vp_center_minimap = [f64::from(vp[0] + vp[2] / 2.), f64::from(vp[1] + vp[3] / 2.)];
        let mapped_world_center = mapping.minimap_to_world(vp_center_minimap);
        let actual_world_center = cam.to_world([viewport[0] + viewport[2] / 2., viewport[1] + viewport[3] / 2.]);
        assert!((mapped_world_center[0] - actual_world_center[0]).abs() < 1e-3);
        assert!((mapped_world_center[1] - actual_world_center[1]).abs() < 1e-3);

        // Aspect ratio preserved: a 300x200 world rect has exact 3:2 minimap aspect ratio.
        let r0 = model.items[0].rect;
        assert!(((r0[2] / r0[3]) - (300.0_f32 / 200.0_f32)).abs() < 1e-4);

        // Clicking a minimap point centres the camera on the matching world point while keeping zoom.
        let target_world = [650., 210.];
        let [nx, ny] = mapping.world_to_norm(target_world);
        core.dispatch(Event::Ui(Panel::Minimap, "minimap:canvas".into(), Value::Point(nx, ny)), &state);
        let after = core.camera();
        assert!((after.zoom - cam.zoom).abs() < 1e-9);
        let new_center = after.to_world([viewport[0] + viewport[2] / 2., viewport[1] + viewport[3] / 2.]);
        assert!((new_center[0] - target_world[0]).abs() < 1e-3);
        assert!((new_center[1] - target_world[1]).abs() < 1e-3);
    }

    #[test]
    fn hidden_on_empty_board_and_respects_camera_lock() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Empty", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1000., 700.]), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ToggleMinimap), &state);
        assert!(core.panel(Panel::Minimap).is_none());

        let board = Board::from_items("Filled", vec![rect("a", 0., 0., 400., 200.)], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        assert!(core.panel(Panel::Minimap).is_some());

        core.dispatch(Event::Set("canvasLocked".into(), crate::settings::Value::Bool(true)), &state);
        let cam_before = core.camera();
        core.dispatch(Event::Ui(Panel::Minimap, "minimap:canvas".into(), Value::Point(0.25, 0.25)), &state);
        assert_eq!(core.camera(), cam_before);
    }
}

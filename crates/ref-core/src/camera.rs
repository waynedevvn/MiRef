//! Viewport camera projection, zooming, and board fitting.
use ref_editor::{Kind, Node};

/// Lowest allowed camera zoom factor.
pub const ZOOM_MIN: f64 = 0.001;
/// Highest allowed camera zoom factor.
pub const ZOOM_MAX: f64 = 8.0;
/// Multiplicative step used by zoom-in and zoom-out actions.
pub const ZOOM_STEP: f64 = 1.2;

/// Screen-space camera offset, zoom factor, and optional horizontal view mirror.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Horizontal translation in screen pixels.
    pub x: f64,
    /// Vertical translation in screen pixels.
    pub y: f64,
    /// Scale factor from world units to screen pixels.
    pub zoom: f64,
    /// View-only horizontal mirror; never mutates board items or syncs to peers.
    pub flip_x: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self { x: 0., y: 0., zoom: 1., flip_x: false }
    }
}

impl Camera {
    /// Signed horizontal scale from world units to screen pixels.
    pub fn scale_x(&self) -> f64 {
        if self.flip_x { -self.zoom } else { self.zoom }
    }

    /// Convert a screen position into world coordinates.
    pub fn to_world(&self, screen: [f64; 2]) -> [f64; 2] {
        [(screen[0] - self.x) / self.scale_x(), (screen[1] - self.y) / self.zoom]
    }

    /// Convert a world position into screen coordinates.
    pub fn to_screen(&self, world: [f64; 2]) -> [f64; 2] {
        [world[0] * self.scale_x() + self.x, world[1] * self.zoom + self.y]
    }

    /// Project a world rectangle `[x, y, w, h]` into a normalized screen rectangle `[left, top, w, h]`.
    pub fn rect_to_screen(&self, rect: [f64; 4]) -> [f64; 4] {
        let a = self.to_screen([rect[0], rect[1]]);
        let b = self.to_screen([rect[0] + rect[2], rect[1] + rect[3]]);
        [a[0].min(b[0]), a[1].min(b[1]), (a[0] - b[0]).abs(), (a[1] - b[1]).abs()]
    }

    /// Toggle horizontal mirroring while keeping the world point at `anchor_screen_x` fixed on screen.
    pub fn set_flip_x(self, flip_x: bool, anchor_screen_x: f64) -> Camera {
        if self.flip_x == flip_x {
            return self;
        }
        Camera { x: 2. * anchor_screen_x - self.x, y: self.y, zoom: self.zoom, flip_x }
    }

    /// Zoom to `next` (clamped to supported bounds) while keeping `screen` fixed.
    pub fn zoom_at(self, screen: [f64; 2], next: f64) -> Camera {
        if !next.is_finite() {
            return self;
        }
        let zoom = next.clamp(ZOOM_MIN, ZOOM_MAX);
        let world = self.to_world(screen);
        let sx = if self.flip_x { -zoom } else { zoom };
        Camera {
            x: screen[0] - world[0] * sx,
            y: screen[1] - world[1] * zoom,
            zoom,
            flip_x: self.flip_x,
        }
    }

    /// This camera held so that `extent` (`[left, top, right, bottom]`, world) cannot be lost from `area` (`[x, y, w, h]`,
    /// screen): on each axis all of it stays in the area, or as much as half the area when it is larger than that, and it is
    /// never smaller than a quarter of its fitted size. `before` is the camera the person came from.
    pub fn kept(self, before: Camera, extent: [f64; 4], area: [f64; 4]) -> Camera {
        if area[2] <= 0. || area[3] <= 0. || extent.iter().any(|v| !v.is_finite()) {
            return self;
        }
        let least = Camera::fit(extent, area).zoom / 4.;
        let mut camera = self;
        if camera.zoom < least && camera.zoom < before.zoom {
            // At the limit already: the wheel changes nothing (zooming back around the centre would drift).
            if before.zoom <= least * 1.001 { camera = Camera { flip_x: self.flip_x, ..before }; }
            else { camera = camera.zoom_at([area[0] + area[2] / 2., area[1] + area[3] / 2.], least); }
        }
        let shown = camera.rect_to_screen([extent[0], extent[1], extent[2] - extent[0], extent[3] - extent[1]]);
        let push = |at: f64, size: f64, from: f64, room: f64| {
            let keep = size.min(room / 2.);
            (from + keep - (at + size)).max(0.) + (from + room - keep - at).min(0.)
        };
        camera.x += push(shown[0], shown[2], area[0], area[2]);
        camera.y += push(shown[1], shown[3], area[1], area[3]);
        camera
    }

    /// Camera after the canvas area changes from `old` to `new` (`[x, y, w, h]`) with
    /// `scaleSceneOnResize`: zoom scales by the smaller side ratio and the world point at the
    /// old centre stays at the new centre, so the scene keeps its proportion in the window (`#126`).
    pub fn scaled_for_resize(self, old: [f64; 4], new: [f64; 4]) -> Camera {
        if old[2] < 1. || old[3] < 1. || new[2] < 1. || new[3] < 1. { return self; }
        let ratio = (new[2] / old[2]).min(new[3] / old[3]);
        if !ratio.is_finite() || ratio <= 0. { return self; }
        let world = self.to_world([old[0] + old[2] / 2., old[1] + old[3] / 2.]);
        let zoom = (self.zoom * ratio).clamp(ZOOM_MIN, ZOOM_MAX);
        let sx = if self.flip_x { -zoom } else { zoom };
        Camera {
            x: new[0] + new[2] / 2. - world[0] * sx,
            y: new[1] + new[3] / 2. - world[1] * zoom,
            zoom,
            flip_x: self.flip_x,
        }
    }

    /// Center `extent` (`[x0, y0, x1, y1]`) inside `area` (`[x, y, w, h]` on screen) at zoom <= 2.
    pub fn fit(extent: [f64; 4], area: [f64; 4]) -> Camera {
        Self::fit_flipped(extent, area, false)
    }

    /// Center `extent` inside `area` at zoom <= 2 while preserving the horizontal view mirror state.
    pub fn fit_flipped(extent: [f64; 4], area: [f64; 4], flip_x: bool) -> Camera {
        let ew = (extent[2] - extent[0]).max(1.);
        let eh = (extent[3] - extent[1]).max(1.);
        let zoom = (area[2] / ew).min(area[3] / eh).clamp(ZOOM_MIN, 2.);
        let sx = if flip_x { -zoom } else { zoom };
        let cx = (extent[0] + extent[2]) / 2.;
        let cy = (extent[1] + extent[3]) / 2.;
        let x = area[0] + area[2] / 2. - cx * sx;
        let y = area[1] + area[3] / 2. - cy * zoom;
        Camera { x, y, zoom, flip_x }
    }
}

/// Measure the axis-aligned world bounds `[x0, y0, x1, y1]` covering `items`, including rotation.
pub fn extent(items: &[&Node]) -> Option<[f64; 4]> {
    extent_with_headings(items, default_heading_height)
}

fn default_heading_height(item: &Node) -> f64 {
    if item.kind == Kind::Page { 28. * item.text_scale } else { 0. }
}

/// Measure the axis-aligned world bounds `[x0, y0, x1, y1]` of one item, including rotation and page heading.
pub(crate) fn item_extent(item: &Node) -> [f64; 4] {
    item_extent_with_heading(item, &default_heading_height)
}

fn item_extent_with_heading(item: &Node, heading_height: &impl Fn(&Node) -> f64) -> [f64; 4] {
    // Open paths paint outside their centreline box (half the stroke and the line ends), so
    // their extent follows the same selection ink rectangle as the frame and handles.
    let open_path = crate::markup::is_open_path(item);
    let mut box_rect = if open_path {
        crate::select::world_ink_bounds(item)
    } else {
        let (s, c) = item.rotation.to_radians().sin_cos();
        let w = (item.width * c).abs() + (item.height * s).abs();
        let h = (item.width * s).abs() + (item.height * c).abs();
        let x = item.x + (item.width - w) / 2.;
        let y = item.y + (item.height - h) / 2.;
        [x, y, x + w, y + h]
    };
    if !open_path {
        if item.shape == Some(ref_editor::ShapeKind::SpeechBubble) {
            let (s, c) = item.rotation.to_radians().sin_cos();
            let tail = match item.tail {
                Some([tx, ty]) if tx.is_finite() && ty.is_finite() => [tx, ty],
                _ => crate::markup::DEFAULT_TAIL,
            };
            let lx = tail[0] * item.width;
            let ly = tail[1] * item.height;
            let cx = item.x + item.width / 2.;
            let cy = item.y + item.height / 2.;
            let dx = lx - item.width / 2.;
            let dy = ly - item.height / 2.;
            let wx = cx + dx * c - dy * s;
            let wy = cy + dx * s + dy * c;
            box_rect[0] = box_rect[0].min(wx);
            box_rect[1] = box_rect[1].min(wy);
            box_rect[2] = box_rect[2].max(wx);
            box_rect[3] = box_rect[3].max(wy);
        }
        let pad = crate::markup::stroke_radius(item);
        let top = box_rect[1];
        box_rect[0] -= pad;
        box_rect[1] = (top - pad).min(top - heading_height(item));
        box_rect[2] += pad;
        box_rect[3] += pad;
    }
    box_rect
}

pub(crate) fn extent_with_headings(
    items: &[&Node],
    heading_height: impl Fn(&Node) -> f64,
) -> Option<[f64; 4]> {
    let mut out: Option<[f64; 4]> = None;
    for item in items {
        let box_rect = item_extent_with_heading(item, &heading_height);
        out = Some(out.map_or(box_rect, |cur| [
            cur[0].min(box_rect[0]),
            cur[1].min(box_rect[1]),
            cur[2].max(box_rect[2]),
            cur[3].max(box_rect[3]),
        ]));
    }
    out.filter(|e| e[2] > e[0] && e[3] > e[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_round_trip() {
        let cam = Camera { x: -120.5, y: 84.25, zoom: 1.75, flip_x: false };
        for screen in [[0., 0.], [400., 300.], [1280., 720.]] {
            let back = cam.to_screen(cam.to_world(screen));
            assert!((back[0] - screen[0]).abs() < 1e-9);
            assert!((back[1] - screen[1]).abs() < 1e-9);
        }
    }

    #[test]
    fn zoom_at_keeps_point_fixed() {
        let cam = Camera { x: 40., y: -30., zoom: 1.5, flip_x: false };
        let anchor = [320., 240.];
        let world_before = cam.to_world(anchor);
        let zoomed = cam.zoom_at(anchor, 3.0);
        assert_eq!(zoomed.zoom, 3.0);
        let world_after = zoomed.to_world(anchor);
        assert!((world_after[0] - world_before[0]).abs() < 1e-9);
        assert!((world_after[1] - world_before[1]).abs() < 1e-9);
        assert_eq!(cam.zoom_at(anchor, 0.00001).zoom, ZOOM_MIN);
        assert_eq!(cam.zoom_at(anchor, 100.0).zoom, ZOOM_MAX);
    }

    #[test]
    fn fit_centers_extent() {
        let cam = Camera::fit([100., 200., 500., 400.], [50., 60., 800., 600.]);
        assert_eq!(cam.zoom, 2.0);
        let center = cam.to_screen([300., 300.]);
        assert!((center[0] - 450.).abs() < 1e-9);
        assert!((center[1] - 360.).abs() < 1e-9);
    }

    #[test]
    fn flipped_camera_round_trip_anchor_zoom_fit_and_rects() {
        let base = Camera { x: 100., y: 40., zoom: 2.0, flip_x: false };
        let anchor_x = 720.;
        let world_center = base.to_world([anchor_x, 450.]);
        let flipped = base.set_flip_x(true, anchor_x);
        assert!(flipped.flip_x);
        // The world point at anchor_x stays fixed, while off-center points mirror around anchor_x.
        let center_after = flipped.to_screen(world_center);
        assert!((center_after[0] - anchor_x).abs() < 1e-9);
        assert!((center_after[1] - 450.).abs() < 1e-9);
        let right_world = base.to_world([anchor_x + 120., 450.]);
        let mirrored = flipped.to_screen(right_world);
        assert!((mirrored[0] - (anchor_x - 120.)).abs() < 1e-9);

        // Screen <-> world round-trip under flip.
        for screen in [[0., 0.], [310.5, 420.25], [1440., 900.]] {
            let back = flipped.to_screen(flipped.to_world(screen));
            assert!((back[0] - screen[0]).abs() < 1e-9);
            assert!((back[1] - screen[1]).abs() < 1e-9);
        }

        // Unflipping around the same anchor is an exact involution.
        assert_eq!(flipped.set_flip_x(false, anchor_x), base);

        // Zoom at cursor keeps cursor world point fixed while preserving flip_x.
        let cursor = [410., 290.];
        let before = flipped.to_world(cursor);
        let zoomed = flipped.zoom_at(cursor, 3.5);
        assert!(zoomed.flip_x);
        let after = zoomed.to_world(cursor);
        assert!((after[0] - before[0]).abs() < 1e-9);
        assert!((after[1] - before[1]).abs() < 1e-9);

        // rect_to_screen always yields positive width and mirrors the left edge.
        let r = flipped.rect_to_screen([10., 20., 100., 50.]);
        assert!((r[2] - 200.).abs() < 1e-9);
        assert!((r[3] - 100.).abs() < 1e-9);
        let right_edge = flipped.to_screen([10., 20.])[0];
        let left_edge = flipped.to_screen([110., 20.])[0];
        assert!((r[0] - left_edge).abs() < 1e-9);
        assert!((r[0] + r[2] - right_edge).abs() < 1e-9);

        // fit_flipped centers the extent while keeping flip_x enabled.
        let fitted = Camera::fit_flipped([100., 200., 500., 400.], [50., 60., 800., 600.], true);
        assert!(fitted.flip_x);
        let fc = fitted.to_screen([300., 300.]);
        assert!((fc[0] - 450.).abs() < 1e-9);
        assert!((fc[1] - 360.).abs() < 1e-9);
    }

    #[test]
    fn extent_includes_rotated_speech_bubble_tail() {
        let mut bubble = crate::tool::place(crate::tool::Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        bubble.stroke = "transparent".into();
        bubble.x = 0.;
        bubble.y = 0.;
        bubble.width = 200.;
        bubble.height = 100.;
        bubble.shape = Some(ref_editor::ShapeKind::SpeechBubble);
        bubble.tail = Some([0.25, 1.5]); // local [50, 150] -> extends below y = 100

        let ext0 = extent(&[&bubble]).unwrap();
        assert_eq!(ext0, [0., 0., 200., 150.]);

        // Rotate 90° clockwise around centre (100, 50):
        // local (50, 150) -> dx = -50, dy = 100 -> world (100 - 100, 50 - 50) = (0, 0).
        // Try tail [0.5, 2.0] -> local (100, 200) -> dx = 0, dy = 150 -> rotated world (100 - 150, 50) = (-50, 50).
        bubble.tail = Some([0.5, 2.0]);
        bubble.rotation = 90.;
        let ext90 = extent(&[&bubble]).unwrap();
        assert!((ext90[0] - (-50.)).abs() < 1e-6, "min_x={}", ext90[0]);
        assert!((ext90[1] - (-50.)).abs() < 1e-6, "min_y={}", ext90[1]);
        assert!((ext90[2] - 150.).abs() < 1e-6, "max_x={}", ext90[2]);
        assert!((ext90[3] - 150.).abs() < 1e-6, "max_y={}", ext90[3]);
    }

    #[test]
    fn markup_render_extent_includes_rotated_stroke_width() {
        let mut path = crate::library::item("stroke", Kind::Path, 0., 0.);
        path.width = 80.;
        path.height = 2.;
        path.rotation = 90.;
        path.stroke = "#ffcc00".into();
        path.stroke_width = 48.;
        let bounds = extent(&[&path]).unwrap();
        for (actual, expected) in bounds.into_iter().zip([15., -63., 65., 65.]) {
            assert!((actual - expected).abs() < 1e-9, "{bounds:?}");
        }
    }

    #[test]
    fn open_path_extent_includes_arrowheads() {
        let mut arrow = crate::library::item("arrow", Kind::Path, 0., 0.);
        arrow.width = 100.;
        arrow.height = 1.;
        arrow.points = vec![[0., 0.], [100., 0.]];
        arrow.stroke = "#2458d3".into();
        arrow.stroke_width = 4.;
        arrow.end_head = Some(ref_editor::LineEnd::Arrow);
        let wing = crate::heads::size(4.) * 0.5f64.sin();
        let bounds = extent(&[&arrow]).unwrap();
        // The wings reach past the 2-unit stroke padding, so the filled sheet covers them.
        for (actual, expected) in bounds.into_iter().zip([-2., -wing - 2., 102., wing + 2.]) {
            assert!((actual - expected).abs() < 1e-9, "{bounds:?}");
        }
    }

    #[test]
    fn a_kept_camera_never_loses_the_drawing() {
        let (extent, area) = ([0., 0., 400., 800.], [100., 0., 1000., 800.]);
        let fit = Camera::fit(extent, area);
        let seen = |c: Camera| {
            let r = c.rect_to_screen([0., 0., 400., 800.]);
            let side = |at: f64, size: f64, from: f64, room: f64| ((at + size).min(from + room) - at.max(from)) / size.min(room / 2.);
            [side(r[0], r[2], area[0], area[2]), side(r[1], r[3], area[1], area[3])]
        };
        assert_eq!(fit.kept(fit, extent, area), fit, "a view that shows it is left alone");
        for by in [[9e4, 0.], [-9e4, 0.], [0., 9e4], [-9e4, -9e4]] {
            for zoom in [fit.zoom, fit.zoom / 3., 6.] {
                let far = Camera { x: fit.x + by[0], y: fit.y + by[1], zoom, flip_x: false };
                assert!(seen(far.kept(fit, extent, area)).iter().all(|v| *v > 0.999), "{by:?} {zoom}");
            }
        }
        // Zooming out stops at a quarter of the fitted size, and one more turn of the wheel moves nothing.
        let small = fit.zoom_at([150., 90.], fit.zoom / 50.).kept(fit, extent, area);
        assert!((small.zoom - fit.zoom / 4.).abs() < 1e-9);
        assert_eq!(small.zoom_at([150., 90.], small.zoom / 1.2).kept(small, extent, area), small);
    }
}

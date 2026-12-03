//! View-only "focus" toggle (PureRef): the first double-click on an image, GIF, video, frame, or
//! group zooms and pans so the target fills the window, the next one animates back to the exact
//! previous view. The board is never touched and nothing reaches the undo stack: only the camera moves.
use crate::{Core, Effect, camera::{self, Camera, ZOOM_MAX, ZOOM_MIN}};

/// Length of the focus / restore animation, under the 250 ms ceiling.
pub const ANIM_MS: u64 = 200;
/// Share of the window the focused item may fill (the rest is the margin).
const FILL: f64 = 0.94;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Item(String),
    Group(String),
}

#[derive(Clone, Debug)]
struct Focus {
    target: Target,
    /// The view before focusing, restored exactly.
    prev: Camera,
    /// The view the focus produced; any other camera means the user moved on.
    at: Camera,
}

#[derive(Clone, Copy, Debug)]
struct Anim {
    from: Camera,
    to: Camera,
    start: u64,
}

/// Focus state of the open board's view.
#[derive(Default)]
pub(crate) struct State {
    focus: Option<Focus>,
    anim: Option<Anim>,
    /// Target camera of an animation frozen by a `PointerDown` during the current `dispatch` call,
    /// so a double-click mid-focus still restores `focus.prev` while any other press drops it.
    interrupted_target: Option<Camera>,
    reduced_motion: bool,
}

impl State {
    /// Update the reduced-motion preference. When enabled while an animation is running, clears the
    /// active animation immediately and returns `true` so callers redraw the settled view.
    pub(crate) fn set_reduced_motion(&mut self, on: bool) -> bool {
        self.reduced_motion = on;
        self.interrupted_target = None;
        on && self.anim.take().is_some()
    }

    /// End a running animation at its target (the logical camera already holds it); the focus is kept,
    /// so the next double-click still restores. Returns `true` when an animation was stopped.
    pub(crate) fn settle(&mut self) -> bool {
        self.interrupted_target = None;
        self.anim.take().is_some()
    }

    /// Clear the transient target recorded for a `PointerDown` that froze an in-flight animation.
    pub(crate) fn clear_interrupted(&mut self) {
        self.interrupted_target = None;
    }

    /// Forget the focus (board switched or closed).
    pub(crate) fn clear(&mut self) {
        self.focus = None;
        self.anim = None;
        self.interrupted_target = None;
    }
}

/// Camera that fills `area` with `extent`, centred, with a small margin (zoom may exceed the fit cap of 2).
fn fill(extent: [f64; 4], area: [f64; 4], flip_x: bool) -> Camera {
    let ew = (extent[2] - extent[0]).max(1.);
    let eh = (extent[3] - extent[1]).max(1.);
    let zoom = ((area[2] * FILL) / ew).min((area[3] * FILL) / eh).clamp(ZOOM_MIN, ZOOM_MAX);
    let sx = if flip_x { -zoom } else { zoom };
    let (cx, cy) = ((extent[0] + extent[2]) / 2., (extent[1] + extent[3]) / 2.);
    Camera {
        x: area[0] + area[2] / 2. - cx * sx,
        y: area[1] + area[3] / 2. - cy * zoom,
        zoom,
        flip_x,
    }
}

fn ease_out(t: f64) -> f64 {
    1. - (1. - t).powi(3)
}

/// The camera to draw now: the board camera, or a point on the running focus animation.
pub(crate) fn shown(core: &Core) -> Camera {
    let Some(a) = core.focus.anim.filter(|_| core.board.is_some()) else { return core.camera };
    // A newer camera change (wheel, pan) cancels the animation.
    if a.to != core.camera {
        return core.camera;
    }
    let t = core.device.now_ms().saturating_sub(a.start) as f64 / ANIM_MS as f64;
    if !(0. ..1.).contains(&t) {
        return core.camera;
    }
    let k = ease_out(t);
    let mix = |p: f64, q: f64| p + (q - p) * k;
    Camera { x: mix(a.from.x, a.to.x), y: mix(a.from.y, a.to.y), zoom: mix(a.from.zoom, a.to.zoom), flip_x: a.to.flip_x }
}

/// Whether the drawn camera is still moving, so the shell keeps repainting every frame.
pub(crate) fn animating(core: &Core) -> bool {
    core.board.is_some() && core.focus.anim.is_some_and(|a| {
        a.to == core.camera && core.device.now_ms().saturating_sub(a.start) < ANIM_MS
    })
}

/// Freeze a running focus animation at its currently shown frame before input hit-testing or
/// wheel/pinch navigation. Returns `true` when an active animation was stopped. When `keep_focus`
/// is true (`PointerDown`), the interrupted target is kept for that single dispatch so a
/// double-click mid-focus still restores `prev`.
pub(crate) fn freeze(core: &mut Core, keep_focus: bool) -> bool {
    if !animating(core) {
        core.focus.anim = None;
        core.focus.interrupted_target = None;
        return false;
    }
    let current = shown(core);
    let target = core.camera;
    core.focus.anim = None;
    core.focus.interrupted_target = keep_focus.then_some(target);
    core.camera = current;
    true
}

/// Result of [`toggle`].
pub(crate) struct Toggled {
    pub effects: Vec<Effect>,
    /// `true` when the view went back to the saved one (media is already playing then).
    pub restored: bool,
}

/// Whether `item` belongs to `group` or to a nested group inside it.
fn item_in_group(board: &crate::doc::Board, item: &ref_editor::Node, group: &str) -> bool {
    item.group.as_deref().is_some_and(|g| crate::doc::in_group_subtree(board.groups(), g, group))
}

fn target_exists(core: &Core, target: &Target) -> bool {
    let Some(board) = core.board.as_ref() else { return false };
    match target {
        Target::Item(id) => board.get(id).is_some(),
        Target::Group(group) => board.items().into_iter().any(|item| {
            !item.hidden
                && core.modes.shows(item)
                && item_in_group(board, item, group)
        }),
    }
}

fn target_extent(core: &Core, target: &Target) -> Option<[f64; 4]> {
    let board = core.board.as_ref()?;
    match target {
        Target::Item(id) => {
            let item = board.get(id).filter(|n| !n.hidden)?;
            Some(camera::item_extent(item))
        }
        Target::Group(group) => {
            let members: Vec<_> = board
                .items()
                .into_iter()
                .filter(|item| {
                    !item.hidden
                        && core.modes.shows(item)
                        && item_in_group(board, item, group)
                })
                .collect();
            camera::extent(&members)
        }
    }
}

/// Double-click on item `id`: restore the saved view when the view is still the one focusing `id`
/// made, otherwise focus `id` (a stale focus is dropped without restoring).
pub(crate) fn toggle(core: &mut Core, id: &str) -> Toggled {
    toggle_target(core, Target::Item(id.to_owned()))
}

/// Double-click on outermost group `root`: restore the saved view when the view is still the one
/// focusing `root` made, otherwise focus the whole group to fill the window.
pub(crate) fn toggle_group(core: &mut Core, root: &str) -> Toggled {
    toggle_target(core, Target::Group(root.to_owned()))
}

fn toggle_target(core: &mut Core, target: Target) -> Toggled {
    let none = Toggled { effects: Vec::new(), restored: false };
    if crate::modes::camera_locked(core) {
        return none;
    }
    let interrupted = core.focus.interrupted_target.take();
    let live = core.focus.focus.clone().filter(|f| {
        f.target == target
            && (f.at == core.camera || interrupted == Some(f.at))
            && target_exists(core, &f.target)
    });
    let (cam_target, focused) = if let Some(f) = live {
        core.focus.focus = None;
        (f.prev, false)
    } else {
        core.focus.focus = None;
        if core.viewport[2] <= 0. || core.viewport[3] <= 0. {
            return none;
        }
        let Some(extent) = target_extent(core, &target) else { return none };
        let cam_target = fill(extent, core.viewport, core.camera.flip_x);
        core.focus.focus = Some(Focus { target, prev: core.camera, at: cam_target });
        (cam_target, true)
    };
    let from = shown(core);
    let now = core.device.now_ms();
    // No clock (tests, headless) or reduced motion: jump.
    core.focus.anim = (!core.focus.reduced_motion && now > 0 && from != cam_target)
        .then_some(Anim { from, to: cam_target, start: now });
    crate::sync::stop_following(core);
    core.camera = cam_target;
    Toggled { effects: vec![Effect::View], restored: !focused }
}

/// Items Space / ← / → walk, in the slideshow's spatial order (top to bottom, left to right).
fn walk_order(core: &Core) -> Vec<String> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let shown: Vec<_> = board.items().into_iter().filter(|i| !i.hidden && core.modes.shows(i)).collect();
    crate::modes::slideshow_order(&shown, &[]).0
}

/// Focus `id` without ever restoring: a live focus keeps its saved view, so Space (or a double-click)
/// on the final image still returns to the view before the first focus.
fn go_to(core: &mut Core, id: &str) -> Vec<Effect> {
    if crate::modes::camera_locked(core) || core.viewport[2] <= 0. || core.viewport[3] <= 0. {
        return Vec::new();
    }
    let target = Target::Item(id.to_owned());
    let Some(extent) = target_extent(core, &target) else { return Vec::new() };
    let interrupted = core.focus.interrupted_target.take();
    let prev = match core.focus.focus.take() {
        Some(f) if f.at == core.camera || interrupted == Some(f.at) => f.prev,
        _ => core.camera,
    };
    let cam_target = fill(extent, core.viewport, core.camera.flip_x);
    core.focus.focus = Some(Focus { target, prev, at: cam_target });
    let from = shown(core);
    let now = core.device.now_ms();
    core.focus.anim = (!core.focus.reduced_motion && now > 0 && from != cam_target)
        .then_some(Anim { from, to: cam_target, start: now });
    crate::sync::stop_following(core);
    core.camera = cam_target;
    vec![Effect::View]
}

/// `Space`: focus the selected image (or the one under the pointer), or restore the view when it is
/// already focused.
pub(crate) fn focus_image(core: &mut Core) -> Vec<Effect> {
    let selected = core.selection.as_slice().first().cloned();
    // Hover-focus (empty selection): the zoomed item has moved off the pointer, so a second Space restores
    // the saved view of the live focus instead of re-hit-testing.
    if selected.is_none() {
        let live = core.focus.focus.as_ref().filter(|f| {
            f.at == core.camera || core.focus.interrupted_target == Some(f.at)
        });
        if let Some(target) = live.map(|f| f.target.clone()) {
            return toggle_target(core, target).effects;
        }
    }
    let id = selected.or_else(|| {
        let at = core.last_pointer?;
        let board = core.board.as_ref()?;
        let items: Vec<_> = board.items().into_iter().filter(|i| !i.hidden && core.modes.shows(i)).collect();
        let cam = shown(core);
        let world = cam.to_world(at);
        crate::select::hit_any_at(&items, world, cam.zoom).map(|idx| items[idx].id.clone())
    });
    let Some(id) = id else {
        return vec![Effect::Notice(crate::i18n::tr("Select an image to focus.").into_owned())];
    };
    let in_group = core.board.as_ref().and_then(|b| b.get(&id)).is_some_and(|n| n.group.is_some());
    if in_group && core.selection.len() > 1 {
        let root = core.board.as_ref().and_then(|b| b.get(&id).and_then(|n| b.item_outermost_group(n))).map(str::to_owned);
        if let Some(root) = root {
            return toggle_group(core, &root).effects;
        }
    }
    toggle(core, &id).effects
}

/// `→` / `←`: select and focus the next / previous image, wrapping round the board.
pub(crate) fn step(core: &mut Core, forward: bool) -> Vec<Effect> {
    let order = walk_order(core);
    if order.is_empty() {
        return vec![Effect::Notice(crate::i18n::tr("Nothing to focus.").into_owned())];
    }
    let current = match core.focus.focus.as_ref().map(|f| &f.target) {
        Some(Target::Item(id)) => Some(id.clone()),
        _ => core.selection.first().cloned(),
    };
    let n = order.len();
    let next = match current.and_then(|id| order.iter().position(|o| *o == id)) {
        Some(i) => if forward { (i + 1) % n } else { (i + n - 1) % n },
        None => if forward { 0 } else { n - 1 },
    };
    let id = order[next].clone();
    let mut effects = go_to(core, &id);
    if core.selection.as_slice() != [id.as_str()] {
        core.selection = vec![id];
        effects.push(Effect::Selection);
    }
    effects
}

#[cfg(test)]
mod tests {
    use crate::{Core, Event, camera::Camera, doc, gesture, library};
    use ref_editor::Kind;

    fn core() -> Core {
        let mut a = library::item("a", Kind::Image, 100., 100.);
        (a.width, a.height, a.asset) = (300., 200., Some("a".repeat(64)));
        let mut b = library::item("b", Kind::Image, 1000., 1000.);
        (b.width, b.height, b.asset) = (200., 200., Some("b".repeat(64)));
        let mut c = Core::new(Box::new(library::tests::Memory::default()), 1);
        c.dispatch(Event::Open(doc::Board::from_items("F", vec![a, b], 1).unwrap()), &Default::default());
        c.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        c.set_camera(Camera { x: 10., y: 20., zoom: 0.5, flip_x: false });
        c
    }

    fn dbl(c: &mut Core, at: [f64; 2]) {
        let p = gesture::Pointer { held: None,
            at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks: 2, space: false, pressure: None,
        };
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerDown(p.clone()), &st);
        c.dispatch(Event::PointerUp(p), &st);
    }

    fn dbl_item(c: &mut Core, id: &str) {
        let at = screen_of(c, id);
        dbl(c, at);
    }

    fn screen_of(c: &Core, id: &str) -> [f64; 2] {
        let n = c.board().unwrap().get(id).unwrap();
        c.camera().to_screen([n.x + n.width / 2., n.y + n.height / 2.])
    }

    #[test]
    fn hover_space_restores_after_the_zoomed_item_moves_off_the_pointer() {
        use crate::action::Action;
        let mut c = core();
        let before = c.camera();
        let st = c.ui_state(false, false);
        c.last_pointer = Some(screen_of(&c, "a"));
        c.dispatch(Event::Run(Action::FocusImage), &st);
        assert_ne!(c.camera(), before);
        c.last_pointer = Some([1., 1.]); // the zoomed image no longer sits under the pointer
        c.dispatch(Event::Run(Action::FocusImage), &st);
        assert_eq!(c.camera(), before);
    }

    #[test]
    fn space_focuses_selection_and_restores_and_arrows_cycle_keeping_the_first_view() {
        use crate::action::Action;
        let mut c = core();
        let before = c.camera();
        let st = c.ui_state(false, false);
        c.selection = vec!["a".into()];
        c.dispatch(Event::Run(Action::FocusImage), &st);
        assert_ne!(c.camera(), before);
        c.dispatch(Event::Run(Action::FocusImage), &st);
        assert_eq!(c.camera(), before);
        c.dispatch(Event::Run(Action::FocusImage), &st);
        c.dispatch(Event::Run(Action::FocusNextImage), &st);
        assert_eq!(c.selection(), ["b".to_string()]);
        let b_view = c.camera();
        c.dispatch(Event::Run(Action::FocusNextImage), &st); // wraps to a
        assert_eq!(c.selection(), ["a".to_string()]);
        c.dispatch(Event::Run(Action::FocusPreviousImage), &st); // back to b
        assert_eq!(c.selection(), ["b".to_string()]);
        assert_eq!(c.camera(), b_view);
        c.dispatch(Event::Run(Action::FocusImage), &st); // restores the view from before the first focus
        assert_eq!(c.camera(), before);
    }

    #[test]
    fn focus_fills_the_window_then_restores_the_identical_view() {
        let mut c = core();
        let before = c.camera();
        let (rev, items) = (c.board().unwrap().revision(), c.board().unwrap().items().len());
        dbl_item(&mut c, "a");
        let r = c.camera().rect_to_screen([100., 100., 300., 200.]);
        assert!((r[0] + r[2] / 2. - 400.).abs() < 1e-6 && (r[1] + r[3] / 2. - 300.).abs() < 1e-6, "centred {r:?}");
        assert!(r[2] <= 800. && r[3] <= 600. && (r[2] > 700. || r[3] > 500.), "fills with a margin {r:?}");
        dbl(&mut c, [400., 300.]);
        assert_eq!(c.camera(), before, "exact previous view");
        assert_eq!(c.board().unwrap().revision(), rev, "board untouched");
        assert_eq!(c.board().unwrap().items().len(), items);
        assert!(!c.board().unwrap().can_undo(), "nothing on the undo stack");
    }

    #[test]
    fn pan_after_focus_makes_the_next_double_click_focus_the_item_under_the_pointer() {
        let mut c = core();
        let before = c.camera();
        dbl_item(&mut c, "a");
        let focused = c.camera();
        let st = c.ui_state(false, false);
        c.dispatch(Event::Wheel(gesture::Wheel { at: [400., 300.], dx: 0., dy: -100., ctrl: false, shift: false, alt: false, lines: false, precise: false }), &st);
        assert_ne!(c.camera(), focused, "wheel moved the view");
        let moved = c.camera();
        dbl_item(&mut c, "b");
        assert_ne!(c.camera(), before, "no stale restore");
        assert_ne!(c.camera(), moved);
        let r = c.camera().rect_to_screen([1000., 1000., 200., 200.]);
        assert!((r[0] + r[2] / 2. - 400.).abs() < 1e-6, "b is centred {r:?}");
    }

    #[test]
    fn double_click_press_that_drags_moves_the_item_instead_of_focusing() {
        let mut c = core();
        let before = c.camera();
        let at = screen_of(&c, "a");
        let p = |at: [f64; 2], clicks| gesture::Pointer { held: None,
            at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks, space: false, pressure: None,
        };
        for (ev, clicks) in [(0, 1), (1, 1), (0, 2)] {
            let st = c.ui_state(false, false);
            c.dispatch(if ev == 0 { Event::PointerDown(p(at, clicks)) } else { Event::PointerUp(p(at, clicks)) }, &st);
        }
        assert_eq!(c.camera(), before, "the second press alone does not focus");
        let to = [at[0] + 60., at[1] + 30.];
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerMove(p(to, 0)), &st);
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerUp(p(to, 0)), &st);
        assert_eq!(c.camera(), before, "a drag never focuses");
        let a = c.board().unwrap().get("a").unwrap();
        assert!((a.x - 220.).abs() < 1e-6 && (a.y - 160.).abs() < 1e-6, "moved by the drag: {}, {}", a.x, a.y);
    }

    use std::{cell::Cell, rc::Rc};
    struct Clock(Rc<Cell<u64>>);
    impl crate::Device for Clock {
        fn now_ms(&self) -> u64 { self.0.get() }
        fn node_id(&self) -> String { String::new() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
    }

    fn clocked() -> (Core, Rc<Cell<u64>>) {
        let t = Rc::new(Cell::new(1000));
        let mut c = core();
        c.set_device(Box::new(Clock(t.clone())));
        (c, t)
    }

    /// A real double-click: a completed click, then the second press.
    fn click_click(c: &mut Core, id: &str) {
        let at = screen_of(c, id);
        for clicks in [1, 2] {
            let p = gesture::Pointer { held: None,
                at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
                clicks, space: false, pressure: None,
            };
            let st = c.ui_state(false, false);
            c.dispatch(Event::PointerDown(p.clone()), &st);
            let st = c.ui_state(false, false);
            c.dispatch(Event::PointerUp(p), &st);
        }
    }

    #[test]
    fn animation_runs_on_the_clock_and_reduced_motion_jumps() {
        let (mut c, t) = clocked();
        let from = c.camera();
        dbl_item(&mut c, "a");
        let target = c.camera();
        assert!(c.camera_animating());
        assert_ne!(target, from, "the logical camera is the target at once");
        assert_eq!(c.shown_camera(), from, "drawing starts at the old view");
        t.set(1100);
        let mid = c.shown_camera();
        assert!(mid != from && mid != target && c.camera_animating());
        assert_eq!(c.camera(), target, "the clock never moves the logical camera");
        t.set(1000 + super::ANIM_MS);
        assert!(!c.camera_animating());
        assert_eq!(c.shown_camera(), target);
        c.set_reduced_motion(true);
        dbl(&mut c, [400., 300.]);
        assert!(!c.camera_animating(), "reduced motion skips the animation");
        assert_eq!(c.shown_camera(), from);
    }

    #[test]
    fn set_camera_keeps_target_and_focus_while_wheel_and_pinch_start_from_shown_camera() {
        let (mut c, t) = clocked();
        let before = c.camera();
        // A shell re-applying the camera it read (mount, rebind) mid-animation keeps the target.
        dbl_item(&mut c, "a");
        let target = c.camera();
        t.set(1050);
        c.set_camera(c.camera());
        assert!(!c.camera_animating());
        assert_eq!((c.camera(), c.shown_camera()), (target, target));
        dbl(&mut c, [400., 300.]);
        assert_eq!(c.camera(), before, "the focus survived: the next double-click restores");

        // Wheel mid-animation starts from the shown camera (not the destination zoom).
        t.set(2000);
        dbl_item(&mut c, "a");
        t.set(2050);
        let mid_wheel = c.shown_camera();
        assert_ne!(mid_wheel, c.camera());
        let wheel_ev = gesture::Wheel {
            at: [320., 240.], dx: 0., dy: -100., ctrl: false, shift: false, alt: false, lines: false, precise: false,
        };
        let st = c.ui_state(false, false);
        c.dispatch(Event::Wheel(wheel_ev.clone()), &st);
        assert!(!c.camera_animating());
        assert_eq!(c.shown_camera(), c.camera());
        let mut from_shown = core();
        from_shown.set_camera(mid_wheel);
        let st = from_shown.ui_state(false, false);
        from_shown.dispatch(Event::Wheel(wheel_ev), &st);
        assert_eq!(c.camera(), from_shown.camera(), "wheel starts from shown camera");

        // Pinch mid-animation also starts from the shown camera.
        t.set(3000);
        c.set_camera(before);
        dbl_item(&mut c, "a");
        t.set(3050);
        let mid_pinch = c.shown_camera();
        assert_ne!(mid_pinch, c.camera());
        let st = c.ui_state(false, false);
        c.dispatch(Event::Pinch { at: [360., 260.], delta: 0.25, alt: false }, &st);
        assert!(!c.camera_animating());
        assert_eq!(c.shown_camera(), c.camera());
        assert_eq!(c.camera(), mid_pinch.zoom_at([360., 260.], mid_pinch.zoom * 1.25), "pinch starts from shown camera");
    }

    #[test]
    fn press_and_drag_during_restore_hits_the_shown_item_not_the_destination_item() {
        let (mut c, t) = clocked();
        // Place `b` directly under pixel [400, 300] in the destination (`before`) view:
        // before = Camera { x: 10, y: 20, zoom: 0.5 } -> [400, 300] is world [780, 560].
        {
            let mut b = c.board().unwrap().get("b").unwrap().clone();
            (b.x, b.y, b.width, b.height) = (680., 460., 200., 200.);
            c.commit_board(ref_editor::Command::Put { items: vec![b] });
        }
        let before = c.camera();
        let pixel = [400., 300.];
        // Focus `a` (centred at [400, 300]), let it settle, then start restoring back to `before`.
        dbl_item(&mut c, "a");
        t.set(1000 + super::ANIM_MS);
        assert!(!c.camera_animating());
        t.set(2000);
        dbl(&mut c, pixel);
        assert_eq!(c.camera(), before, "logical camera is the destination");
        assert!(c.camera_animating());

        // Early in restore (t = 2020), `a` is still under [400, 300] in `shown_camera()`, while `b`
        // occupies [400, 300] in the destination view (`c.camera()`).
        t.set(2020);
        let shown = c.shown_camera();
        assert_ne!(shown, before);
        let a_before = c.board().unwrap().get("a").unwrap().clone();
        let b_before = c.board().unwrap().get("b").unwrap().clone();
        assert!(crate::select::point_in_item(&a_before, shown.to_world(pixel)), "a is under pixel in shown view");
        assert!(!crate::select::point_in_item(&b_before, shown.to_world(pixel)), "b is not under pixel in shown view");
        assert!(crate::select::point_in_item(&b_before, before.to_world(pixel)), "b is under pixel in destination view");
        assert!(!crate::select::point_in_item(&a_before, before.to_world(pixel)), "a is not under pixel in destination view");

        // Press and drag at `pixel`: must hit and move `a` using `shown`, leaving `b` untouched.
        let ptr = |at: [f64; 2]| gesture::Pointer { held: None,
            at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks: 1, space: false, pressure: None,
        };
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerDown(ptr(pixel)), &st);
        assert!(!c.camera_animating());
        assert_eq!(c.camera(), shown, "press freezes the view at the shown frame");
        assert_eq!(c.selection(), ["a"], "press hit the item visible under the pointer");
        let moved = [pixel[0] + 40., pixel[1]];
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerMove(ptr(moved)), &st);
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerUp(ptr(moved)), &st);

        let a_after = c.board().unwrap().get("a").unwrap();
        let b_after = c.board().unwrap().get("b").unwrap();
        assert!((a_after.x - (a_before.x + 40. / shown.zoom)).abs() < 1e-6, "a moved by shown drag delta");
        assert_eq!((b_after.x, b_after.y), (b_before.x, b_before.y), "destination item b was untouched");
    }

    #[test]
    fn hover_peer_cursor_drops_and_viewport_overlays_use_shown_camera_and_reduced_motion_settles_live_anim() {
        let (mut c, t) = clocked();
        // Put a fixed-screen-size note inside a selected group with `a` (plus enable minimap).
        let mut note = library::item("n", Kind::Note, 120., 120.);
        (note.width, note.height, note.keep_screen_size, note.group) = (180., 80., true, Some("g".into()));
        let mut a = c.board().unwrap().get("a").unwrap().clone();
        a.group = Some("g".into());
        c.commit_board(ref_editor::Command::Put { items: vec![a, note] });
        let st = c.ui_state(false, false);
        c.dispatch(Event::Set("minimap".into(), crate::settings::Value::Bool(true)), &st);

        let before = c.camera();
        // Focus `b` so the animation eases smoothly from `before` (zoom 0.5) to `target` (zoom ~2.82).
        dbl_item(&mut c, "b");
        let target = c.camera();
        t.set(1080);
        let shown = c.shown_camera();
        assert!(c.camera_animating());
        assert!(shown.zoom > before.zoom && shown.zoom < target.zoom);

        // 1. Hover cursor on single selected item `a` tests handles at `shown`, not `target`.
        c.selection = vec!["a".into()];
        let handle_shown = shown.to_screen([400., 300.]); // bottom-right of `a` [100..400, 100..300]
        let handle_target = target.to_screen([400., 300.]);
        assert!(matches!(c.canvas_cursor(Some(handle_shown), false), crate::select::CanvasCursor::Resize(_)));
        // The corner handle is not at `target`; only a side grab band may sit there.
        assert_ne!(
            c.canvas_cursor(Some(handle_target), false),
            c.canvas_cursor(Some(handle_shown), false)
        );

        // 2. PointerMove records outgoing peer cursor in `shown` world coords while advertised
        //    peer-following viewport stays on the logical camera.
        let probe = [250., 200.];
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerMove(gesture::Pointer { held: None,
            at: probe, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks: 0, space: false, pressure: None,
        }), &st);
        assert!(c.camera_animating(), "hover move does not stop the animation");
        assert_eq!(c.sync.local_cursor, Some(shown.to_world(probe)));
        let drop_pt = c.drop_target(Some(probe), false);
        assert_eq!(drop_pt, shown.to_world(probe), "positioned drop uses shown camera");

        // 3. Minimap viewport rect follows `shown` camera (does not jump to `target` mid-ease).
        let minimap_vp = |core: &Core| -> [f32; 4] {
            let node = crate::panels::minimap::build(core).expect("minimap node");
            let crate::ui::Widget::Custom { data, .. } = node.widget else { panic!("expected custom minimap") };
            let v: serde_json::Value = serde_json::from_str(&data).unwrap();
            let arr = v["viewport"].as_array().unwrap();
            [arr[0].as_f64().unwrap() as f32, arr[1].as_f64().unwrap() as f32, arr[2].as_f64().unwrap() as f32, arr[3].as_f64().unwrap() as f32]
        };
        let vp_mid = minimap_vp(&c);

        // 4. Selected group with a keep-screen-size note resolves world bounds at `shown.zoom`.
        c.selection = vec!["a".into(), "n".into()];
        let ov_mid = c.group_selection_overlay().expect("group overlay");
        // Note top-left is [120, 120], stored size 180x80 -> at `shown.zoom`, width on screen is 180 px,
        // so its right edge in screen x is `shown.to_screen([120, 120])[0] + 180`.
        let note_right_screen = shown.to_screen([120., 120.])[0] + 180.;
        let group_right_screen = ov_mid.corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        assert!(
            group_right_screen + 1e-3 >= note_right_screen,
            "group outline must enclose fixed-screen-size note at shown zoom ({group_right_screen} < {note_right_screen})",
        );

        // 5. Enabling reduced motion mid-flight stops the active animation immediately.
        assert!(c.set_reduced_motion(true), "reports that an active animation was stopped");
        assert!(!c.camera_animating());
        assert_eq!(c.shown_camera(), target);
        assert!(!c.set_reduced_motion(true), "no active animation left");
        let vp_end = minimap_vp(&c);
        assert_ne!(vp_mid, vp_end, "minimap viewport was at shown camera mid-ease, not jumped to target");
    }

    #[test]
    fn screen_overlays_follow_the_drawn_camera_and_closing_the_board_stops_the_animation() {
        let (mut c, t) = clocked();
        c.selection = vec!["a".into(), "b".into()];
        let drawn = c.multi_selection_box().unwrap();
        dbl_item(&mut c, "a");
        assert!(c.camera_animating());
        assert_eq!(c.multi_selection_box().unwrap(), drawn, "the box stays on the items as drawn");
        t.set(1000 + super::ANIM_MS);
        assert_ne!(c.multi_selection_box().unwrap(), drawn);
        t.set(2000);
        dbl(&mut c, [400., 300.]);
        assert!(c.camera_animating());
        c.board = None;
        assert!(!c.camera_animating(), "no board, nothing to animate");
    }

    /// Grouped `a` + `b`, or `a` with ink attached: double-click drills in, then focuses and restores.
    #[test]
    fn grouped_and_inked_media_drill_in_then_focus_then_restore() {
        for case in ["group", "ink", "gif"] {
            let mut c = core();
            c.set_capabilities(crate::Capabilities::all().with_canvas_first());
            let mut items: Vec<_> = c.board().unwrap().items().into_iter().cloned().collect();
            if case == "ink" {
                items[0].group = Some(crate::attach::group_id("a"));
                let mut ink = library::item("s", Kind::Path, 150., 150.);
                (ink.width, ink.height, ink.points, ink.group) = (40., 40., vec![[0., 0.], [40., 40.]], items[0].group.clone());
                items.push(ink);
            } else {
                for n in &mut items {
                    n.group = Some("g".into());
                }
                if case == "gif" {
                    items[0].kind = Kind::Gif;
                }
            }
            c.dispatch(Event::Open(doc::Board::from_items("F", items, 1).unwrap()), &Default::default());
            c.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
            c.set_camera(Camera { x: 10., y: 20., zoom: 0.5, flip_x: false });
            let before = c.camera();
            click_click(&mut c, "a");
            assert_eq!(c.selection(), &["a".to_owned()][..], "{case}: the member is selected alone");
            if case == "ink" {
                // An attached ink group stays one unit: the first double-click drills in, the next focuses.
                assert_eq!(c.camera(), before, "{case}: drills in first");
                click_click(&mut c, "a");
            }
            assert_ne!(c.camera(), before, "{case}: the member focuses");
            click_click(&mut c, "a");
            assert_eq!(c.camera(), before, "{case}: and restores");
        }
    }

    #[test]
    fn locked_media_focuses_and_restores() {
        let mut c = core();
        let mut items: Vec<_> = c.board().unwrap().items().into_iter().cloned().collect();
        items[0].locked = true;
        c.dispatch(Event::Open(doc::Board::from_items("F", items, 1).unwrap()), &Default::default());
        c.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        c.set_camera(Camera { x: 10., y: 20., zoom: 0.5, flip_x: false });
        let before = c.camera();
        click_click(&mut c, "a");
        assert_ne!(c.camera(), before, "a locked image still focuses");
        assert!(!c.board().unwrap().can_undo());
        click_click(&mut c, "a");
        assert_eq!(c.camera(), before);
    }

    fn click_click_at(c: &mut Core, at: [f64; 2]) -> Vec<crate::Effect> {
        let mut effects = Vec::new();
        for clicks in [1, 2] {
            let p = gesture::Pointer { held: None,
                at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
                clicks, space: false, pressure: None,
            };
            let st = c.ui_state(false, false);
            effects.extend(c.dispatch(Event::PointerDown(p.clone()), &st));
            let st = c.ui_state(false, false);
            effects.extend(c.dispatch(Event::PointerUp(p), &st));
        }
        effects
    }

    /// Double-clicking a group's empty interior or frame edge focuses the whole group and restores on the
    /// next double-click (selected, unselected, or locked); dragging on the second press does not focus.
    #[test]
    fn group_frame_double_click_focuses_whole_group_and_restores() {
        for case in ["selected_empty", "selected_border", "unselected_empty", "locked_empty"] {
            let mut a = library::item("a", Kind::Image, 100., 100.);
            (a.width, a.height, a.asset, a.group) = (200., 200., Some("a".repeat(64)), Some("g".into()));
            let mut b = library::item("b", Kind::Image, 500., 100.);
            (b.width, b.height, b.asset, b.group) = (200., 200., Some("b".repeat(64)), Some("g".into()));
            if case == "locked_empty" {
                a.locked = true;
                b.locked = true;
            }
            let mut c = Core::new(Box::new(library::tests::Memory::default()), 1);
            c.dispatch(Event::Open(doc::Board::from_items("G", vec![a, b], 1).unwrap()), &Default::default());
            c.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
            c.set_camera(Camera { x: 10., y: 20., zoom: 0.5, flip_x: false });
            if case.starts_with("selected") {
                c.selection = vec!["a".into(), "b".into()];
            }
            let before = c.camera();
            let rev = c.board().unwrap().revision();
            // World gap between `a` (100..300) and `b` (500..700) is x=400, y=200; top border edge
            // away from the Top resize handle (x=400) is x=350, y=97.
            let target_world = if case == "selected_border" { [350., 97.] } else { [400., 200.] };
            let at = c.camera().to_screen(target_world);

            click_click_at(&mut c, at);
            // Group bounds are [100, 100]..[700, 300] (600 x 200).
            let r = c.camera().rect_to_screen([100., 100., 600., 200.]);
            assert!((r[0] + r[2] / 2. - 400.).abs() < 1e-6 && (r[1] + r[3] / 2. - 300.).abs() < 1e-6, "{case}: group centred {r:?}");
            assert!(r[2] <= 800. && r[3] <= 600. && (r[2] > 740. || r[3] > 540.), "{case}: group fills window {r:?}");
            if case != "locked_empty" {
                assert_eq!(c.selection(), &["a".to_owned(), "b".to_owned()][..], "{case}: whole group stays selected");
            }

            let restore_at = c.camera().to_screen(target_world);
            click_click_at(&mut c, restore_at);
            assert_eq!(c.camera(), before, "{case}: second double-click restores exact view");
            assert_eq!(c.board().unwrap().revision(), rev, "{case}: board untouched");
            assert!(!c.board().unwrap().can_undo(), "{case}: nothing on undo stack");
        }

        // Dragging on the second press in the empty gap runs a marquee instead of focusing.
        let mut a = library::item("a", Kind::Image, 100., 100.);
        (a.width, a.height, a.asset, a.group) = (200., 200., Some("a".repeat(64)), Some("g".into()));
        let mut b = library::item("b", Kind::Image, 500., 100.);
        (b.width, b.height, b.asset, b.group) = (200., 200., Some("b".repeat(64)), Some("g".into()));
        let mut c = Core::new(Box::new(library::tests::Memory::default()), 1);
        c.dispatch(Event::Open(doc::Board::from_items("G", vec![a, b], 1).unwrap()), &Default::default());
        c.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        c.set_camera(Camera { x: 10., y: 20., zoom: 0.5, flip_x: false });
        let before = c.camera();
        let at = c.camera().to_screen([400., 200.]);
        let ptr = |pos: [f64; 2], clicks| gesture::Pointer { held: None,
            at: pos, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks, space: false, pressure: None,
        };
        let st = c.ui_state(false, false);
        c.dispatch(Event::PointerDown(ptr(at, 1)), &st);
        c.dispatch(Event::PointerUp(ptr(at, 1)), &st);
        c.dispatch(Event::PointerDown(ptr(at, 2)), &st);
        c.dispatch(Event::PointerMove(ptr([at[0] + 40., at[1] + 20.], 0)), &st);
        c.dispatch(Event::PointerUp(ptr([at[0] + 40., at[1] + 20.], 0)), &st);
        assert_eq!(c.camera(), before, "dragging a marquee on click 2 never focuses the group");
    }

    /// Double-clicking a member inside a focused group drills in (then focuses that member),
    /// double-clicking a grouped note/text edits it, and double-clicking a Frame border focuses it.
    #[test]
    fn group_member_drill_in_text_edit_and_frame_focus_all_keep_working() {
        let mut a = library::item("a", Kind::Image, 100., 100.);
        (a.width, a.height, a.asset, a.group) = (200., 200., Some("a".repeat(64)), Some("g".into()));
        let mut n = library::item("n", Kind::Note, 500., 100.);
        (n.width, n.height, n.group) = (200., 200., Some("g".into()));
        let mut f = library::item("f", Kind::Frame, 1000., 100.);
        (f.width, f.height) = (300., 200.);
        let mut c = Core::new(Box::new(library::tests::Memory::default()), 1);
        c.set_capabilities(crate::Capabilities::all().with_canvas_first());
        c.dispatch(Event::Open(doc::Board::from_items("G", vec![a, n, f], 1).unwrap()), &Default::default());
        c.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        c.set_camera(Camera { x: 10., y: 20., zoom: 0.5, flip_x: false });
        let before = c.camera();

        // 1. Focus the group via its empty gap, then drill into `a` and focus `a` (does not restore `before`).
        let gap = c.camera().to_screen([400., 200.]);
        click_click_at(&mut c, gap);
        let group_cam = c.camera();
        assert_ne!(group_cam, before, "group focused");
        click_click(&mut c, "a");
        assert_eq!(c.selection(), &["a".to_owned()][..], "a click on a member selects it alone");
        assert_ne!(c.camera(), group_cam, "member double-click focuses it at once");
        assert_ne!(c.camera(), before, "focusing a member does not restore the group's previous view");
        click_click(&mut c, "a");
        assert_eq!(c.camera(), group_cam, "restores back to the group view");

        // 2. Double-clicking a grouped note begins text edit rather than focusing the group.
        c.set_camera(before);
        c.selection = vec!["a".into(), "n".into()];
        let note_at = screen_of(&c, "n");
        let fx = click_click_at(&mut c, note_at);
        assert!(fx.iter().any(|e| matches!(e, crate::Effect::BeginEdit(id) if id == "n")), "grouped note edits: {fx:?}");
        assert_eq!(c.camera(), before, "editing a note never zooms");

        // 3. Double-clicking a Frame's border edge (away from resize handles) focuses the Frame and restores.
        c.selection.clear();
        let edge_world = [1080., 100.];
        let edge_at = c.camera().to_screen(edge_world);
        click_click_at(&mut c, edge_at);
        let r = c.camera().rect_to_screen([1000., 100., 300., 200.]);
        assert!((r[0] + r[2] / 2. - 400.).abs() < 1e-6 && (r[1] + r[3] / 2. - 300.).abs() < 1e-6, "frame centred {r:?}");
        let edge_focused = c.camera().to_screen(edge_world);
        click_click_at(&mut c, edge_focused);
        assert_eq!(c.camera(), before, "frame focus restores");
    }
}

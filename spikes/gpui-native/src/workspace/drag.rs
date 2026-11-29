//! Pure fake-clock state machine for dragging one tab by its strip.
//!
//! The window host feeds pointer positions, the strip layout of the window under the pointer and an
//! explicit `now`. This module never reads a clock, asks the OS, or mutates the workspace: it emits
//! [`DragEffect`]s in order and the caller applies them to [`super::Workspace`] and to native window
//! creation. That keeps every transition (slop, tear-off hysteresis, insertion slots, the 350 ms
//! hover deadline, Escape/capture loss and the single-use drop) deterministic in unit tests.
//!
//! A tab drag crosses windows, so one client point cannot describe it. [`PointerFrame`] separates
//! the screen point (slop and floating-window position), the strip under the pointer with the
//! pointer in *that* window's client points, and the pointer converted into the docked window even
//! when it is outside that window. Tear-off and re-dock are measured as a 2D distance to the strip,
//! so dragging sideways out of a strip also tears the tab out and a pointer beside a strip never
//! re-docks it.
//!
//! [`TabHover`] is the shared 350 ms deadline: tab reorders only preview, while a cross-board item
//! drag (Wave 5) activates and hydrates the hovered tab when the deadline fires.
//!
//! Wave 1 scaffold: wired to native pointer tracking in Wave 5; drop the `dead_code` allowance once
//! the drag coordinator calls it.
#![allow(dead_code)]

use std::time::Duration;

use super::{TabId, WindowId};

/// Logical points a press may travel before it becomes a tab move instead of a click.
pub const SLOP: f32 = 4.0;

/// Distance outside a strip that tears the tab into its own window.
pub const TEAR_OFF_DISTANCE: f32 = 48.0;

/// Distance back inside a strip that re-docks a floating tab. Smaller than
/// [`TEAR_OFF_DISTANCE`], so a pointer hovering in the band keeps whichever state it already has.
pub const REATTACH_DISTANCE: f32 = 12.0;

/// Continuous hover on another tab before it activates (and hydrates, if it is a lazy restore tab).
pub const HOVER_ACTIVATE: Duration = Duration::from_millis(350);

/// A point in screen (display) points for [`TabDrag`], or in one window's logical client points for
/// [`StripLayout`] and [`TabHover`]. The host does the conversion; this module never guesses it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn distance(self, other: Self) -> f32 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

/// Axis-aligned rectangle in one window's logical client coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(left: f32, top: f32, width: f32, height: f32) -> Self {
        Self { left, top, width, height }
    }

    pub fn right(self) -> f32 {
        self.left + self.width
    }

    pub fn bottom(self) -> f32 {
        self.top + self.height
    }

    pub fn center_x(self) -> f32 {
        self.left + self.width / 2.0
    }

    pub fn contains(self, at: Point) -> bool {
        at.x >= self.left && at.x <= self.right() && at.y >= self.top && at.y <= self.bottom()
    }

    /// Two-dimensional distance to this rectangle: zero while the point is inside it.
    pub fn distance(self, at: Point) -> f32 {
        let dx = if at.x < self.left {
            self.left - at.x
        } else if at.x > self.right() {
            at.x - self.right()
        } else {
            0.0
        };
        let dy = if at.y < self.top {
            self.top - at.y
        } else if at.y > self.bottom() {
            at.y - self.bottom()
        } else {
            0.0
        };
        dx.hypot(dy)
    }
}

/// One tab's hit rectangle inside its window's strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabBounds {
    pub tab: TabId,
    pub rect: Rect,
}

impl TabBounds {
    pub const fn new(tab: TabId, rect: Rect) -> Self {
        Self { tab, rect }
    }
}

/// The tab strip geometry of one window, in that window's logical client points.
#[derive(Clone, Debug, PartialEq)]
pub struct StripLayout {
    pub window: WindowId,
    /// The titlebar band that holds the tabs. Leaving this band tears a tab out.
    pub strip: Rect,
    /// Visible tabs in display order, left to right.
    pub tabs: Vec<TabBounds>,
}

impl StripLayout {
    pub fn new(window: WindowId, strip: Rect, tabs: Vec<TabBounds>) -> Self {
        Self { window, strip, tabs }
    }

    /// Insertion slot for pointer `x`: the number of tabs whose midpoint is left of the pointer,
    /// in `0..=tabs.len()`. Dropping at the returned slot inserts before that many tabs.
    pub fn insertion_slot(&self, x: f32) -> usize {
        self.tabs.iter().filter(|tab| x > tab.rect.center_x()).count()
    }

    /// The tab under a point, if any.
    pub fn tab_at(&self, at: Point) -> Option<TabId> {
        self.tabs.iter().find(|tab| tab.rect.contains(at)).map(|tab| tab.tab)
    }
}

/// One pointer sample, split into the coordinate frames the host already has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerFrame<'a> {
    /// Pointer position in screen (display) points. Slop and every floating effect use this frame.
    pub screen: Point,
    /// The strip layout of the window under the pointer, plus the pointer in **that** window's
    /// logical client points.
    pub target: Option<(&'a StripLayout, Point)>,
    /// Pointer in the logical client points of the window that owns the currently docked strip,
    /// even when the pointer is over another window or outside every window. `None` while floating
    /// or when that window is gone; a missing sample is treated as "left the strip".
    pub docked: Option<Point>,
}

impl<'a> PointerFrame<'a> {
    pub fn new(screen: Point, target: Option<(&'a StripLayout, Point)>, docked: Option<Point>) -> Self {
        Self { screen, target, docked }
    }

    /// A sample with no window under the pointer. Only valid for a floating tab drag.
    pub fn floating(screen: Point) -> Self {
        Self { screen, target: None, docked: None }
    }
}

/// Where the held tab currently would land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// A strip insertion preview.
    Strip { window: WindowId, slot: usize },
    /// No strip: the tab is in a floating window following the screen pointer.
    Floating { at: Point },
}

/// Where a released tab lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DropTarget {
    Strip { window: WindowId, slot: usize },
    /// Released away from every strip: the torn-off window keeps its current screen position.
    Floating { at: Point },
}

/// Why a held drag was rolled back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
    Escape,
    CaptureLost,
    WindowDestroyed,
    InvalidTarget,
    SourceClosed,
}

/// Chooser-facing decisions, applied in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DragEffect {
    /// The press crossed [`SLOP`]; the tab click must be suppressed from now on.
    Armed,
    /// The strip insertion preview moved. Show it; the tab is not reordered until [`DragEffect::Drop`].
    Insertion { window: WindowId, slot: usize },
    /// The tab left every strip for the first time: create/bind its floating window at the screen
    /// point `at` and transfer the live tab into it.
    TearOff { at: Point },
    /// The floating window already exists and the tab moved away from a strip again: re-show it at
    /// the screen point `at` (an already visible floating window only needs to follow the pointer).
    Float { at: Point },
    /// Commit the move once. No effect is emitted after this one.
    Drop { target: DropTarget },
    /// Roll the uncommitted move back once. No effect is emitted after this one.
    Cancel { reason: CancelReason },
}

/// Drag phase. `Dropped` and `Cancelled` are terminal: every later input is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragPhase {
    Pressed,
    Armed,
    Dropped,
    Cancelled,
}

impl DragPhase {
    pub fn is_terminal(self) -> bool {
        matches!(self, DragPhase::Dropped | DragPhase::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hover {
    window: WindowId,
    tab: TabId,
    since: Duration,
    fired: bool,
}

/// Fake-clock "hover another tab for [`HOVER_ACTIVATE`]" tracker.
///
/// Shared by tab reordering (which only previews the hovered tab) and cross-board item drags
/// (Wave 5), which activate and hydrate the hovered tab after the deadline. It never reads a clock:
/// the host calls [`observe`](Self::observe) on pointer moves and [`poll`](Self::poll) on moves and
/// idle ticks, and invalidates the hover when its tab or window closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabHover {
    hover: Option<Hover>,
}

impl TabHover {
    pub const fn new() -> Self {
        Self { hover: None }
    }

    /// Track the tab under the pointer. `target` is the strip under it plus the pointer in that
    /// window's client points; `ignore` is the tab being dragged, which never starts a deadline.
    pub fn observe(&mut self, now: Duration, target: Option<(&StripLayout, Point)>, ignore: Option<TabId>) {
        let hovered = target.and_then(|(layout, at)| {
            if !layout.strip.contains(at) {
                return None;
            }
            let tab = layout.tab_at(at)?;
            if ignore == Some(tab) {
                return None;
            }
            Some((layout.window, tab))
        });
        match hovered {
            Some((window, tab)) => {
                let unchanged = self.hover.is_some_and(|hover| hover.window == window && hover.tab == tab);
                if !unchanged {
                    self.hover = Some(Hover { window, tab, since: now, fired: false });
                }
            }
            None => self.hover = None,
        }
    }

    /// The tab whose deadline is running, if any.
    pub fn target(&self) -> Option<(WindowId, TabId)> {
        self.hover.map(|hover| (hover.window, hover.tab))
    }

    /// Whether the deadline already fired for the current target.
    pub fn has_fired(&self) -> bool {
        self.hover.is_some_and(|hover| hover.fired)
    }

    /// Emit the hovered tab once the deadline has passed. Fires once per hovered tab.
    pub fn poll(&mut self, now: Duration) -> Option<(WindowId, TabId)> {
        let hover = self.hover.as_mut()?;
        if hover.fired || now.saturating_sub(hover.since) < HOVER_ACTIVATE {
            return None;
        }
        hover.fired = true;
        Some((hover.window, hover.tab))
    }

    /// The pointer left every strip, or the drag ended/was cancelled.
    pub fn clear(&mut self) {
        self.hover = None;
    }

    /// The hovered tab closed. A later sample starts a fresh deadline.
    pub fn invalidate_tab(&mut self, tab: TabId) -> bool {
        if self.hover.is_some_and(|hover| hover.tab == tab) {
            self.hover = None;
            true
        } else {
            false
        }
    }

    /// The hovered window was destroyed.
    pub fn invalidate_window(&mut self, window: WindowId) -> bool {
        if self.hover.is_some_and(|hover| hover.window == window) {
            self.hover = None;
            true
        } else {
            false
        }
    }
}

/// One held tab drag. Created on tab press; feeds moves and the release.
#[derive(Debug)]
pub struct TabDrag {
    tab: TabId,
    origin_window: WindowId,
    /// Screen point of the press, so slop never subtracts two windows' client coordinates.
    press: Point,
    phase: DragPhase,
    placement: Placement,
    /// A floating window has been requested at some point during this drag (see [`Self::placement`]
    /// for where the tab currently is).
    floating: bool,
    /// Strip of the window the tab is currently docked to, kept so the tear-off band stays
    /// measurable after the pointer moves over another window or outside every window.
    docked_strip: Rect,
    cancel_reason: Option<CancelReason>,
}

impl TabDrag {
    /// Start tracking a tab press at screen point `pressed`. `origin` is the strip that contains the
    /// pressed tab and `slot` is that tab's current index. The press itself does not arm anything.
    pub fn press(tab: TabId, origin: &StripLayout, slot: usize, pressed: Point) -> Self {
        Self {
            tab,
            origin_window: origin.window,
            press: pressed,
            phase: DragPhase::Pressed,
            placement: Placement::Strip { window: origin.window, slot },
            floating: false,
            docked_strip: origin.strip,
            cancel_reason: None,
        }
    }

    pub fn tab(&self) -> TabId {
        self.tab
    }

    pub fn origin_window(&self) -> WindowId {
        self.origin_window
    }

    pub fn phase(&self) -> DragPhase {
        self.phase
    }

    /// Whether the press became a move (and therefore not a tab click).
    pub fn armed(&self) -> bool {
        matches!(self.phase, DragPhase::Armed | DragPhase::Dropped)
    }

    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// A floating window has been requested for this drag.
    pub fn is_floating(&self) -> bool {
        self.floating
    }

    pub fn cancel_reason(&self) -> Option<CancelReason> {
        self.cancel_reason
    }

    /// Feed one pointer move.
    ///
    /// The host passes the strip layout of the window under the pointer plus the pointer in that
    /// window's client points. It also passes the pointer converted into the docked window's client
    /// points, which keeps the tear-off band measurable even while the pointer is elsewhere. Pass
    /// `None` only when no registered window is under the pointer.
    pub fn moved(&mut self, pointer: &PointerFrame<'_>) -> Vec<DragEffect> {
        let mut effects = Vec::new();
        if self.phase.is_terminal() {
            return effects;
        }
        if self.phase == DragPhase::Pressed {
            if self.press.distance(pointer.screen) <= SLOP {
                return effects;
            }
            self.phase = DragPhase::Armed;
            effects.push(DragEffect::Armed);
        }
        self.update_placement(pointer, &mut effects, true);
        effects
    }

    /// Release the pointer. A press that never crossed [`SLOP`] is a click: it emits nothing and
    /// ends the drag. An armed release emits [`DragEffect::Drop`] exactly once.
    pub fn release(&mut self, pointer: &PointerFrame<'_>) -> Vec<DragEffect> {
        let mut effects = Vec::new();
        if self.phase.is_terminal() {
            return effects;
        }
        if self.phase == DragPhase::Pressed {
            if self.press.distance(pointer.screen) <= SLOP {
                // A tab click, handled by the strip's own click path.
                self.phase = DragPhase::Cancelled;
                return effects;
            }
            self.phase = DragPhase::Armed;
            effects.push(DragEffect::Armed);
        }
        // A fast release can cross a threshold without a preceding move sample.
        self.update_placement(pointer, &mut effects, false);
        let target = match self.placement {
            Placement::Strip { window, slot } => DropTarget::Strip { window, slot },
            Placement::Floating { at } => DropTarget::Floating { at },
        };
        self.phase = DragPhase::Dropped;
        effects.push(DragEffect::Drop { target });
        effects
    }

    /// Roll the drag back (Escape, lost capture, destroyed window, invalid target). Emits
    /// [`DragEffect::Cancel`] exactly once.
    pub fn cancel(&mut self, reason: CancelReason) -> Vec<DragEffect> {
        if self.phase.is_terminal() {
            return Vec::new();
        }
        self.phase = DragPhase::Cancelled;
        self.cancel_reason = Some(reason);
        vec![DragEffect::Cancel { reason }]
    }

    pub fn escape(&mut self) -> Vec<DragEffect> {
        self.cancel(CancelReason::Escape)
    }

    pub fn capture_lost(&mut self) -> Vec<DragEffect> {
        self.cancel(CancelReason::CaptureLost)
    }

    fn update_placement(&mut self, pointer: &PointerFrame<'_>, out: &mut Vec<DragEffect>, preview: bool) {
        // 1. A strip under the pointer owns the placement when the pointer is close enough to dock.
        if let Some((layout, at)) = pointer.target {
            let docked_here = matches!(self.placement, Placement::Strip { window, .. } if window == layout.window);
            // Entering a strip needs the reattach margin; once inside, the wider tear-off band keeps
            // the placement stable (the hysteresis band between the two thresholds).
            let threshold = if docked_here {
                TEAR_OFF_DISTANCE
            } else if self.floating {
                REATTACH_DISTANCE
            } else {
                0.0
            };
            if layout.strip.distance(at) <= threshold {
                self.preview_strip(layout, at, out, preview);
                return;
            }
        }

        // 2. Still inside the docked strip's tear-off band, measured in that window's own points
        //    even when the pointer is over another window or outside every window.
        if matches!(self.placement, Placement::Strip { .. })
            && pointer.docked.is_some_and(|at| self.docked_strip.distance(at) <= TEAR_OFF_DISTANCE)
        {
            return;
        }

        // 3. Away from every strip: tear off once, then keep the floating placement following.
        let at = pointer.screen;
        if self.floating {
            if matches!(self.placement, Placement::Strip { .. }) {
                self.placement = Placement::Floating { at };
                out.push(DragEffect::Float { at });
            } else {
                self.placement = Placement::Floating { at };
            }
        } else {
            self.floating = true;
            self.placement = Placement::Floating { at };
            out.push(DragEffect::TearOff { at });
        }
    }

    fn preview_strip(&mut self, layout: &StripLayout, at: Point, out: &mut Vec<DragEffect>, preview: bool) {
        let slot = layout.insertion_slot(at.x);
        // Keep the strip rect current even when the slot did not change (window resized mid-drag).
        self.docked_strip = layout.strip;
        let next = Placement::Strip { window: layout.window, slot };
        if next == self.placement {
            return;
        }
        self.placement = next;
        if preview {
            out.push(DragEffect::Insertion { window: layout.window, slot });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{TabId, WindowId};
    use super::*;

    fn window(id: u64) -> WindowId {
        WindowId(id)
    }

    fn tab(id: u64) -> TabId {
        TabId(id)
    }

    fn millis(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn layout(window: WindowId, tabs: &[(TabId, f32, f32)]) -> StripLayout {
        StripLayout::new(
            window,
            Rect::new(0.0, 0.0, 900.0, 44.0),
            tabs.iter()
                .map(|&(tab, left, right)| TabBounds::new(tab, Rect::new(left, 0.0, right - left, 44.0)))
                .collect(),
        )
    }

    fn sample<'a>(screen: Point, target: Option<(&'a StripLayout, Point)>, docked: Option<Point>) -> PointerFrame<'a> {
        PointerFrame::new(screen, target, docked)
    }

    fn three_tabs(window: WindowId) -> (StripLayout, TabId, TabId, TabId) {
        let (first, second, third) = (tab(1), tab(2), tab(3));
        (layout(window, &[(first, 0.0, 100.0), (second, 100.0, 200.0), (third, 200.0, 300.0)]), first, second, third)
    }

    #[test]
    fn insertion_slots_follow_tab_midpoints() {
        let window = window(1);
        let (strip, _, second, _) = three_tabs(window);
        assert_eq!(strip.insertion_slot(10.0), 0);
        assert_eq!(strip.insertion_slot(50.0), 0, "the midpoint itself belongs to the tab still on its right");
        assert_eq!(strip.insertion_slot(60.0), 1);
        assert_eq!(strip.insertion_slot(150.0), 1);
        assert_eq!(strip.insertion_slot(160.0), 2);
        assert_eq!(strip.insertion_slot(500.0), 3, "past the last midpoint inserts at the end");
        assert_eq!(strip.tab_at(Point::new(150.0, 22.0)), Some(second));
        assert_eq!(strip.tab_at(Point::new(450.0, 22.0)), None);
    }

    #[test]
    fn a_press_without_slop_is_a_click_not_a_move() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        let near = sample(Point::new(52.0, 22.0), Some((&strip, Point::new(52.0, 22.0))), Some(Point::new(52.0, 22.0)));
        assert!(drag.moved(&near).is_empty());
        assert!(!drag.armed());
        assert!(drag.release(&near).is_empty());
        assert_eq!(drag.phase(), DragPhase::Cancelled);
        assert!(drag.cancel_reason().is_none());
    }

    #[test]
    fn slop_arms_the_move_exactly_once() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        let three = sample(Point::new(50.0, 25.0), Some((&strip, Point::new(50.0, 25.0))), Some(Point::new(50.0, 25.0)));
        assert!(drag.moved(&three).is_empty(), "3 px is still a click");
        let five = sample(Point::new(50.0, 27.0), Some((&strip, Point::new(50.0, 27.0))), Some(Point::new(50.0, 27.0)));
        assert_eq!(drag.moved(&five), [DragEffect::Armed]);
        assert!(drag.armed());
        let six = sample(Point::new(50.0, 28.0), Some((&strip, Point::new(50.0, 28.0))), Some(Point::new(50.0, 28.0)));
        assert!(drag.moved(&six).is_empty(), "arming is not repeated");
    }

    #[test]
    fn moving_along_the_strip_reports_the_insertion_slot() {
        let window = window(1);
        let (strip, first, _, _) = three_tabs(window);
        let mut drag = TabDrag::press(first, &strip, 0, Point::new(50.0, 22.0));
        let moved = sample(Point::new(160.0, 22.0), Some((&strip, Point::new(160.0, 22.0))), Some(Point::new(160.0, 22.0)));
        assert_eq!(drag.moved(&moved), [DragEffect::Armed, DragEffect::Insertion { window, slot: 2 }]);
        assert_eq!(drag.placement(), Placement::Strip { window, slot: 2 });
    }

    #[test]
    fn pressing_in_one_window_and_dragging_onto_another_uses_the_screen_slop() {
        let first_window = window(1);
        let second_window = window(2);
        let first_strip = layout(first_window, &[(tab(1), 0.0, 100.0)]);
        let second_strip = layout(second_window, &[(tab(2), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &first_strip, 0, Point::new(50.0, 22.0));

        // Same client point in the second window, a display away: not a click, because the press is
        // compared in screen points.
        let over_second = sample(
            Point::new(1050.0, 22.0),
            Some((&second_strip, Point::new(50.0, 22.0))),
            Some(Point::new(50.0, 22.0)),
        );
        assert_eq!(
            drag.moved(&over_second),
            [DragEffect::Armed, DragEffect::Insertion { window: second_window, slot: 0 }]
        );
        assert!(drag.armed());
    }

    #[test]
    fn tearing_off_needs_the_perpendicular_hysteresis_and_re_docking_uses_the_smaller_margin() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));

        let armed = sample(Point::new(50.0, 30.0), Some((&strip, Point::new(50.0, 30.0))), Some(Point::new(50.0, 30.0)));
        assert_eq!(drag.moved(&armed), [DragEffect::Armed]);
        // 20 px below the strip bottom is inside the tear-off band: no floating window yet.
        let band = sample(Point::new(50.0, 64.0), Some((&strip, Point::new(50.0, 64.0))), Some(Point::new(50.0, 64.0)));
        assert!(drag.moved(&band).is_empty());
        assert!(!drag.is_floating());
        // 49 px below crosses it.
        let outside = sample(Point::new(50.0, 93.0), Some((&strip, Point::new(50.0, 93.0))), Some(Point::new(50.0, 93.0)));
        assert_eq!(drag.moved(&outside), [DragEffect::TearOff { at: Point::new(50.0, 93.0) }]);
        assert!(drag.is_floating());
        // 30 px below is inside the hysteresis band: the floating tab does not re-dock.
        let in_band = sample(Point::new(50.0, 74.0), Some((&strip, Point::new(50.0, 74.0))), Some(Point::new(50.0, 74.0)));
        assert!(drag.moved(&in_band).is_empty());
        // 8 px below is close enough to dock again.
        let near = sample(Point::new(50.0, 52.0), Some((&strip, Point::new(50.0, 52.0))), Some(Point::new(50.0, 52.0)));
        assert_eq!(drag.moved(&near), [DragEffect::Insertion { window, slot: 0 }]);
        // Leaving the strip only a little keeps the docked preview (the wide side of the band).
        assert!(drag.moved(&in_band).is_empty());
        // Crossing the wide threshold floats it again, without creating a second floating window.
        assert_eq!(drag.moved(&outside), [DragEffect::Float { at: Point::new(50.0, 93.0) }]);
    }

    #[test]
    fn tearing_off_horizontally_uses_the_two_dimensional_distance() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        let beyond_right = sample(
            Point::new(1_000.0, 22.0),
            Some((&strip, Point::new(1_000.0, 22.0))),
            Some(Point::new(1_000.0, 22.0)),
        );
        assert_eq!(
            drag.moved(&beyond_right),
            [DragEffect::Armed, DragEffect::TearOff { at: Point::new(1_000.0, 22.0) }],
            "sideways travel out of the strip tears off instead of reordering"
        );
    }

    #[test]
    fn a_converted_pointer_keeps_the_dock_after_leaving_the_window() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));

        // No window under the pointer, but the host still converts the pointer into the docked
        // window: 20 px below the strip is inside the band and must stay docked.
        let over_nothing = sample(Point::new(50.0, 64.0), None, Some(Point::new(50.0, 64.0)));
        assert_eq!(drag.moved(&over_nothing), [DragEffect::Armed]);
        assert!(!drag.is_floating());
        // 56 px below is outside the band even though no strip layout is available.
        let far = sample(Point::new(50.0, 100.0), None, Some(Point::new(50.0, 100.0)));
        assert_eq!(drag.moved(&far), [DragEffect::TearOff { at: Point::new(50.0, 100.0) }]);
    }

    #[test]
    fn a_floating_tab_does_not_redock_beside_the_strip() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        drag.moved(&sample(Point::new(50.0, 93.0), Some((&strip, Point::new(50.0, 93.0))), Some(Point::new(50.0, 93.0))));
        assert!(drag.is_floating());

        // Vertically inside the band but 100 px past the strip's right edge: not a dock target.
        let beside = sample(
            Point::new(1_000.0, 22.0),
            Some((&strip, Point::new(1_000.0, 22.0))),
            Some(Point::new(1_000.0, 22.0)),
        );
        assert!(drag.moved(&beside).is_empty());
        assert_eq!(drag.placement(), Placement::Floating { at: Point::new(1_000.0, 22.0) });
    }

    #[test]
    fn releasing_a_floating_tab_keeps_its_floating_window() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        drag.moved(&sample(Point::new(50.0, 30.0), Some((&strip, Point::new(50.0, 30.0))), Some(Point::new(50.0, 30.0))));
        drag.moved(&sample(Point::new(50.0, 93.0), Some((&strip, Point::new(50.0, 93.0))), Some(Point::new(50.0, 93.0))));
        let released = sample(Point::new(50.0, 120.0), Some((&strip, Point::new(50.0, 120.0))), Some(Point::new(50.0, 120.0)));
        assert_eq!(
            drag.release(&released),
            [DragEffect::Drop { target: DropTarget::Floating { at: Point::new(50.0, 120.0) } }]
        );
        assert_eq!(drag.phase(), DragPhase::Dropped);
    }

    #[test]
    fn releasing_over_another_strip_docks_at_the_insertion_slot() {
        let left = window(1);
        let right = window(2);
        let left_strip = layout(left, &[(tab(1), 0.0, 100.0)]);
        let right_strip = layout(right, &[(tab(2), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &left_strip, 0, Point::new(50.0, 22.0));

        let docked = sample(
            Point::new(1_150.0, 22.0),
            Some((&right_strip, Point::new(150.0, 22.0))),
            Some(Point::new(50.0, 22.0)),
        );
        assert_eq!(
            drag.moved(&docked),
            [DragEffect::Armed, DragEffect::Insertion { window: right, slot: 1 }]
        );
        assert_eq!(
            drag.release(&docked),
            [DragEffect::Drop { target: DropTarget::Strip { window: right, slot: 1 } }]
        );
    }

    #[test]
    fn release_in_the_wider_hysteresis_band_commits_the_redock_preview() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        let at = Point::new(50.0, 93.0);
        drag.moved(&sample(at, None, Some(at)));
        let at = Point::new(50.0, 52.0);
        let just_outside = sample(at, Some((&strip, at)), None);
        assert_eq!(drag.moved(&just_outside), [DragEffect::Insertion { window, slot: 0 }]);
        let at = Point::new(50.0, 74.0);
        assert_eq!(
            drag.release(&sample(at, Some((&strip, at)), Some(at))),
            [DragEffect::Drop { target: DropTarget::Strip { window, slot: 0 } }]
        );
    }

    #[test]
    fn a_fast_release_far_from_the_strip_tears_off_then_drops_once() {
        let window = window(1);
        let strip = layout(window, &[(tab(1), 0.0, 100.0)]);
        let mut drag = TabDrag::press(tab(1), &strip, 0, Point::new(50.0, 22.0));
        let far = sample(Point::new(50.0, 120.0), Some((&strip, Point::new(50.0, 120.0))), Some(Point::new(50.0, 120.0)));
        assert_eq!(
            drag.release(&far),
            [
                DragEffect::Armed,
                DragEffect::TearOff { at: Point::new(50.0, 120.0) },
                DragEffect::Drop { target: DropTarget::Floating { at: Point::new(50.0, 120.0) } },
            ]
        );
        assert!(drag.release(&far).is_empty());
        assert_eq!(drag.phase(), DragPhase::Dropped);
    }

    #[test]
    fn escape_and_capture_loss_cancel_once_and_block_later_drops() {
        let window = window(1);
        let (strip, first, _, _) = three_tabs(window);
        let moved = sample(Point::new(160.0, 22.0), Some((&strip, Point::new(160.0, 22.0))), Some(Point::new(160.0, 22.0)));

        let mut escaped = TabDrag::press(first, &strip, 0, Point::new(50.0, 22.0));
        escaped.moved(&moved);
        assert_eq!(escaped.escape(), [DragEffect::Cancel { reason: CancelReason::Escape }]);
        assert_eq!(escaped.cancel_reason(), Some(CancelReason::Escape));
        let click = sample(Point::new(50.0, 22.0), Some((&strip, Point::new(50.0, 22.0))), Some(Point::new(50.0, 22.0)));
        assert!(escaped.release(&click).is_empty());
        assert!(escaped.escape().is_empty());

        let mut lost = TabDrag::press(first, &strip, 0, Point::new(50.0, 22.0));
        lost.moved(&moved);
        assert_eq!(lost.capture_lost(), [DragEffect::Cancel { reason: CancelReason::CaptureLost }]);
        assert_eq!(lost.phase(), DragPhase::Cancelled);
    }

    #[test]
    fn hovering_another_tab_activates_it_once_after_the_deadline() {
        let window = window(1);
        let (strip, first, second, third) = three_tabs(window);
        let mut hover = TabHover::new();

        // Hovering the dragged tab itself never activates anything.
        hover.observe(millis(0), Some((&strip, Point::new(55.0, 22.0))), Some(first));
        assert_eq!(hover.target(), None);
        assert_eq!(hover.poll(millis(500)), None);

        // Hovering tab two starts the 350 ms deadline.
        hover.observe(millis(600), Some((&strip, Point::new(150.0, 22.0))), Some(first));
        assert_eq!(hover.target(), Some((window, second)));
        assert_eq!(hover.poll(millis(949)), None);
        assert_eq!(hover.poll(millis(950)), Some((window, second)));
        assert_eq!(hover.poll(millis(2_000)), None, "the deadline fires once per hovered tab");

        // Changing the hovered tab restarts the deadline.
        hover.observe(millis(2_100), Some((&strip, Point::new(260.0, 22.0))), Some(first));
        assert_eq!(hover.poll(millis(2_449)), None);
        assert_eq!(hover.poll(millis(2_450)), Some((window, third)));
    }

    #[test]
    fn leaving_or_invalidating_the_hovered_tab_drops_the_deadline() {
        let window = window(1);
        let (strip, _, second, _) = three_tabs(window);
        let mut hover = TabHover::new();

        hover.observe(millis(0), Some((&strip, Point::new(150.0, 22.0))), None);
        assert_eq!(hover.target(), Some((window, second)));
        // Leaving the strip clears the target; re-entering starts a fresh deadline.
        hover.observe(millis(100), None, None);
        assert_eq!(hover.target(), None);
        assert_eq!(hover.poll(millis(500)), None);
        hover.observe(millis(600), Some((&strip, Point::new(150.0, 22.0))), None);
        assert_eq!(hover.poll(millis(949)), None);

        // A pointer beside the strip is not over the tab either.
        hover.observe(millis(1_000), Some((&strip, Point::new(1_000.0, 22.0))), None);
        assert_eq!(hover.target(), None);

        // Invalidation (target closed / window destroyed) clears the deadline immediately.
        hover.observe(millis(1_100), Some((&strip, Point::new(150.0, 22.0))), None);
        assert!(hover.invalidate_tab(second));
        assert_eq!(hover.target(), None);
        assert!(!hover.invalidate_tab(second));
        hover.observe(millis(1_200), Some((&strip, Point::new(150.0, 22.0))), None);
        assert!(hover.invalidate_window(window));
        assert_eq!(hover.target(), None);
        hover.observe(millis(1_300), Some((&strip, Point::new(150.0, 22.0))), None);
        hover.clear();
        assert_eq!(hover.target(), None);
        assert!(!hover.has_fired());
    }
}

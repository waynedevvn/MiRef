//! The movable floating bar (Tool Options, attached to no selection): a "Drag to move" grip on the
//! left edge, the moved place remembered (per session), clamped inside the window and reset by a
//! double-click.
//!
//! A bar that follows a selection (text/note, group, item bars) has no grip and is never moved by
//! the user; it only follows its selection. The overlay HUD lives in
//! its own OS window: its grip (`overlay:drag`) drags that window instead, so it only shares the
//! grip look and tooltip ([`grip`]).
use crate::i18n::tr;
use crate::ui::{Node, Value, Widget};
use crate::{Core, Effect, theme};
use std::collections::BTreeMap;

/// Node id of the grip inside the selection panel (Tool Options Bar and Selection Bar).
pub const GRIP_ID: &str = "sel:bar-grip";

/// Which floating bar a moved place belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BarKind {
    /// Top-centred options bar of the active draw / shape / text tool (nothing selected).
    ToolOptions,
    /// Toolbar of the selected item or group on the web (`!canvas_first`): movable there. Desktop
    /// selection bars only follow their selection and have no grip.
    Selection,
}

/// Places the user dragged bars to, as `[left, top]` in window pixels.
#[derive(Clone, Debug, Default)]
pub struct BarPlaces(BTreeMap<BarKind, [f32; 2]>);

impl BarPlaces {
    /// The remembered place of `kind`, if the user moved it.
    pub fn get(&self, kind: BarKind) -> Option<[f32; 2]> {
        self.0.get(&kind).copied()
    }

    fn set(&mut self, kind: BarKind, at: [f32; 2]) {
        self.0.insert(kind, at);
    }

    fn reset(&mut self, kind: BarKind) -> bool {
        self.0.remove(&kind).is_some()
    }
}

/// The grip node every floating bar starts with: same icon and tooltip everywhere.
pub fn grip(id: &str) -> Node {
    Node::leaf(id, Widget::DragHandle { tooltip: tr("Drag to move").into_owned() })
}

/// The window rectangle `[x, y, w, h]` a bar may be dragged within (`top_offset` clears the tab strip).
pub fn bounds(window_size: [f32; 2], top_offset: f32) -> [f32; 4] {
    let m = theme::SPACE_8;
    let top = m + top_offset.max(0.0);
    [m, top, (window_size[0] - 2. * m).max(0.), (window_size[1] - top - m).max(0.)]
}

/// Keep a bar of `size` fully inside `bounds`, whatever the window size became.
pub fn clamp(at: [f32; 2], size: [f32; 2], bounds: [f32; 4]) -> [f32; 2] {
    let x_max = (bounds[0] + bounds[2] - size[0]).max(bounds[0]);
    let y_max = (bounds[1] + bounds[3] - size[1]).max(bounds[1]);
    [at[0].clamp(bounds[0], x_max), at[1].clamp(bounds[1], y_max)]
}

/// The place of a `kind` bar: the user's (clamped) when moved, else `default`.
pub fn place(core: &Core, kind: BarKind, default: [f32; 2], size: [f32; 2], bounds: [f32; 4]) -> [f32; 2] {
    core.bar_places.get(kind).map_or(default, |at| clamp(at, size, bounds))
}

/// The movable bar the selection panel currently shows: only the Tool Options bar (nothing selected).
/// A bar that follows a selection has no grip and cannot be moved, so it has no kind (`None`).
pub fn selection_panel_kind(core: &Core) -> Option<BarKind> {
    if core.selection.is_empty() {
        Some(BarKind::ToolOptions)
    } else if core.caps.canvas_first {
        None
    } else {
        Some(BarKind::Selection)
    }
}

impl Core {
    /// Whether the user has moved the `kind` bar (its place is pinned instead of following the item).
    pub fn bar_moved(&self, kind: BarKind) -> bool {
        self.bar_places.get(kind).is_some()
    }
}

/// Handle the grip: `Point` stores the dragged place, `DoubleClick` resets it. Other values are ignored.
pub fn handle_grip(core: &mut Core, kind: BarKind, value: Value) -> Vec<Effect> {
    match value {
        Value::Point(x, y) if x.is_finite() && y.is_finite() => {
            core.bar_places.set(kind, [x, y]);
            vec![Effect::View]
        }
        Value::DoubleClick => {
            if core.bar_places.reset(kind) { vec![Effect::View] } else { Vec::new() }
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_the_bar_inside_bounds_after_any_resize() {
        let b = bounds([800., 600.], 0.);
        assert_eq!(clamp([-50., -50.], [300., 40.], b), [b[0], b[1]]);
        let far = clamp([5000., 5000.], [300., 40.], b);
        assert_eq!(far, [b[0] + b[2] - 300., b[1] + b[3] - 40.]);
        // A window smaller than the bar pins it to the top-left instead of panicking.
        assert_eq!(clamp([100., 100.], [900., 40.], bounds([200., 100.], 0.))[0], b[0]);
        // The tab strip offset lowers the top edge.
        assert_eq!(bounds([800., 600.], 36.)[1], theme::SPACE_8 + 36.);
    }
}

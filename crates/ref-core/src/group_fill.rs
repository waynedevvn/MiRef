//! Group background fills: the padded world rectangle behind a group's visible members.
//!
//! The scene builder draws these rectangles and the Select tool treats an exposed one as a click and drag
//! target for the whole group. Stored colours are validated by the model; unreadable values draw nothing.

use std::collections::{BTreeMap, HashMap, HashSet};

use ref_editor::Node;

use crate::Core;

/// World units added around the members on every side. Measured on PureRef 2.1 at three zooms (fill width 432 / 826 /
/// 1576 device px gave 6 / 14.5 / 29 px of margin, so the padding scales with zoom, like the corner radius) and against the owner's shot (15-16 px at zoom ~0.24): 64 world units.
pub const PAD: f64 = 64.0;
/// Corner radius in world units. PureRef scales a group's rounding with zoom exactly like the padding (about 4 / 10 /
/// 18 device px at 0.52x / 1x / 1.9x, and 10 px at 0.2375 px per world unit in the owner's shot): about 42 world
/// units, so no zoom term reaches the drawn geometry.
pub const GROUP_RADIUS: f64 = 42.0;

/// `zoom` snapped to eighth-octave steps (about 4.4 % apart), for corner radii that stay a constant number of
/// screen pixels (PureRef text notes): the geometry only rebuilds a handful of times per zoom doubling.
pub fn radius_zoom(zoom: f64) -> f64 {
    if zoom.is_finite() && zoom > 0. { ((zoom.log2() * 8.).round() / 8.).exp2() } else { 1. }
}

/// One group's background rectangle in world space.
#[derive(Debug, Clone, PartialEq)]
pub struct FillRect {
    /// The group the rectangle belongs to (may be a nested group).
    pub group: String,
    /// Padded `[x, y, w, h]`.
    pub rect: [f64; 4],
    /// `0xRRGGBBAA`.
    pub color: u32,
    /// Draw depth: just below the lowest member.
    pub z: f64,
    /// Nesting depth, 0 for an outermost group.
    pub depth: u32,
    /// Corner radius in world units ([`GROUP_RADIUS`]; the hit test clamps it to half the side).
    pub radius: f64,
}

impl FillRect {
    /// Whether `world` lies inside the rounded rectangle.
    pub fn contains(&self, world: [f64; 2]) -> bool {
        let [x, y, w, h] = self.rect;
        let (px, py) = (world[0] - x, world[1] - y);
        if px < 0. || py < 0. || px > w || py > h {
            return false;
        }
        let r = self.radius.min(w / 2.).min(h / 2.);
        let dx = (r - px).max(px - (w - r)).max(0.);
        let dy = (r - py).max(py - (h - r)).max(0.);
        dx * dx + dy * dy <= r * r
    }
}

/// PureRef's own group background (`items_groups.background_color` of its sheet groups, `#ff171717`).
pub const DEFAULT_FILL: &str = "#171717";
/// Value of the `groupFill` setting when the user last chose "No fill".
const NO_FILL: &str = "none";

/// Transient picker state (the colour being previewed for one group).
#[derive(Debug, Default, Clone)]
pub(crate) struct State {
    /// Group ID and the colour being picked (`None` previews clearing the fill).
    pub preview: Option<(String, Option<String>)>,
    /// The one-visible-member group whose context menu opened the picker.
    pub menu_group: Option<String>,
    /// Geometry of every group with visible members, kept per board revision, zoom and overlay mode.
    cache: std::cell::RefCell<Option<(GeoKey, Vec<Geo>)>>,
}

/// What the cached geometry depends on besides the board revision's own edits.
type GeoKey = ((u64, u64), u64, bool);

/// One group's padded-free bounds, lowest member z and nesting depth.
#[derive(Debug, Clone)]
struct Geo {
    group: String,
    bounds: [f64; 4],
    min_z: f64,
    depth: u32,
}

/// Popover ID of the group background picker.
pub(crate) const POPOVER: &str = "sel:color:group:popover";

impl Core {
    /// Fill for a group created now: the last colour the user picked, nothing after "No fill", else PureRef's default.
    pub(crate) fn new_group_fill(&self) -> Option<String> {
        match self.settings.get("groupFill") {
            Some(crate::settings::Value::Text(v)) if v == NO_FILL => None,
            Some(crate::settings::Value::Text(v)) if !v.is_empty() => Some(v.clone()),
            _ => Some(DEFAULT_FILL.to_owned()),
        }
    }

    /// Remember a picked group background (`None` = "No fill") for the next new group.
    pub(crate) fn remember_group_fill(&mut self, fill: Option<&str>) {
        let value = fill.unwrap_or(NO_FILL).to_owned();
        if self.settings.get("groupFill") == Some(&crate::settings::Value::Text(value.clone())) {
            return;
        }
        let _ = crate::settings::save_key(&*self.store, &mut self.settings, "groupFill", crate::settings::Value::Text(value));
    }

    /// The outermost group of a selected item when that group has exactly one visible member.
    pub(crate) fn single_member_group(&self) -> Option<String> {
        let board = self.board.as_ref()?;
        let [id] = self.selection.as_slice() else { return None };
        let root = board.item_outermost_group(board.get(id)?)?;
        let visible = board
            .items()
            .into_iter()
            .filter(|i| board.item_outermost_group(i) == Some(root) && self.modes.shows(i))
            .count();
        (visible == 1).then(|| root.to_owned())
    }

    /// The outermost group the fill picker edits: the whole selected group, or the one-visible-member group
    /// opened from its context menu.
    pub(crate) fn fill_picker_group(&self) -> Option<String> {
        let board = self.board.as_ref()?;
        if self.selection.len() >= 2 {
            let members = self.selected_group_members()?;
            return board.item_outermost_group(members[0]).map(str::to_owned);
        }
        let root = self.single_member_group()?;
        (self.group_fill.menu_group.as_deref() == Some(root.as_str())).then_some(root)
    }

    /// Whether the picker for `group` is read-only (viewer, no edit rights or a locked member).
    pub(crate) fn fill_picker_locked(&self, group: &str) -> bool {
        let Some(board) = self.board.as_ref() else { return true };
        !self.caps.edit
            || crate::sync::read_only(self)
            || board.items().into_iter().any(|i| i.locked && board.item_outermost_group(i) == Some(group))
    }

    /// The colour drawn for `group` right now: the preview, else the committed fill (`""` for none).
    pub(crate) fn fill_shown(&self, group: &str) -> String {
        if let Some((target, colour)) = &self.group_fill.preview
            && target == group
        {
            return colour.clone().unwrap_or_default();
        }
        self.board
            .as_ref()
            .and_then(|b| b.groups().get(group))
            .and_then(|g| g.fill.clone())
            .unwrap_or_default()
    }

    /// Drop a picker preview that no longer has its picker open on the same group.
    pub(crate) fn drop_stale_fill_preview(&mut self) -> bool {
        let Some((target, _)) = self.group_fill.preview.as_ref() else { return false };
        let open = self.popover.as_deref() == Some(POPOVER) && self.fill_picker_group().as_deref() == Some(target);
        if open {
            return false;
        }
        self.group_fill.preview = None;
        true
    }
}

/// Parse a stored colour; a fully transparent fill is no fill.
fn parse(value: &str) -> Option<u32> {
    crate::theme::parse_hex_rgba(value).filter(|rgba| rgba & 0xff != 0)
}

#[derive(Clone, Copy)]
struct Acc {
    bounds: Option<[f64; 4]>,
    min_z: f64,
}

impl Acc {
    const EMPTY: Acc = Acc { bounds: None, min_z: f64::INFINITY };
    fn merge(&mut self, other: Acc) {
        self.min_z = self.min_z.min(other.min_z);
        self.bounds = match (self.bounds, other.bounds) {
            (Some(a), Some(b)) => Some([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
            (a, b) => a.or(b),
        };
    }
}

/// Resolve each group's layout parent. A merged cycle loses the parent edge of its lowest group ID.
fn layout_parents(ids: &HashSet<&str>, parent_of: &impl Fn(&str) -> Option<String>) -> HashMap<String, Option<String>> {
    let mut out: HashMap<String, Option<String>> = HashMap::with_capacity(ids.len());
    let mut done: HashSet<String> = HashSet::new();
    let mut sorted: Vec<&str> = ids.iter().copied().collect();
    sorted.sort_unstable();
    for start in sorted {
        if done.contains(start) {
            continue;
        }
        let mut stack: Vec<String> = Vec::new();
        let mut on_stack: HashSet<String> = HashSet::new();
        let mut cur = Some(start.to_owned());
        while let Some(id) = cur.take() {
            if done.contains(&id) {
                break;
            }
            if on_stack.contains(&id) {
                let at = stack.iter().position(|s| *s == id).unwrap_or(0);
                if let Some(lowest) = stack[at..].iter().min() {
                    out.insert(lowest.clone(), None);
                }
                break;
            }
            on_stack.insert(id.clone());
            let parent = parent_of(&id);
            out.entry(id.clone()).or_insert(parent.clone());
            stack.push(id);
            cur = parent;
        }
        done.extend(stack);
    }
    out
}

impl Core {
    /// Desktop canvas-first move drag (group frames follow the drag unless a member is leaving).
    fn drag_active(&self) -> bool {
        self.caps.canvas_first && self.caps.edit && self.gesture.is_moving()
    }

    /// Dragged members (id, group root) whose centre is outside the padded frame of the group's other members,
    /// with `dragOutOfGroups` on. Empty unless a canvas-first move drag runs.
    fn leaving_members(&self) -> Vec<(String, String, [f64; 4])> {
        if !self.drag_active() || !crate::modes::setting(self, "dragOutOfGroups") {
            return Vec::new();
        }
        let Some(board) = self.board.as_ref() else { return Vec::new() };
        let zoom = self.camera.zoom;
        let nodes: Vec<Node> = board.preview_nodes().cloned().map(|n| crate::text::from_screen(n, zoom)).collect();
        let moved: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let frames = drop_frames(board, &moved);
        leaving_in(board, &nodes, &frames)
    }

    /// While a move drag runs (canvas-first): the padded world rect `[x0, y0, x1, y1]` to outline, and whether it is
    /// dimmed. `dragIntoGroups`: the group that would receive a dragged item that belongs to no group (centre inside
    /// its frame, the dragged items excluded), solid. `dragOutOfGroups`: the frame a dragged member is leaving
    /// (the other members' bounds), dimmed. `None` otherwise.
    pub fn drop_highlight(&self) -> Option<([f64; 4], bool)> {
        if !self.drag_active() {
            return None;
        }
        let board = self.board.as_ref()?;
        if let Some((_, _, rect)) = self.leaving_members().into_iter().next() {
            return Some((rect, true));
        }
        if !crate::modes::setting(self, "dragIntoGroups") {
            return None;
        }
        let zoom = self.camera.zoom;
        let nodes: Vec<Node> = board.preview_nodes().cloned().map(|n| crate::text::from_screen(n, zoom)).collect();
        let moved: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let frames = drop_frames(board, &moved);
        nodes.iter().filter(|n| n.kind != ref_editor::Kind::Connector).find_map(|n| {
            if board.get(&n.id).is_none_or(|old| old.group.is_some()) {
                return None;
            }
            let centre = [n.x + n.width / 2., n.y + n.height / 2.];
            pick_frame(&frames, centre).map(|(_, r)| (r, false))
        })
    }

    /// Background rectangles of filled groups in draw order (z, then depth, then group ID).
    ///
    /// The group geometry is cached per board revision, zoom and overlay mode; colours and the picker preview are
    /// applied after the lookup, so a fill-only edit or a colour preview never rescans the board.
    pub fn group_fills(&self) -> Vec<FillRect> {
        if self.waiting_for_access() || self.modes.slideshow.is_some() {
            return Vec::new();
        }
        let Some(board) = self.board.as_ref() else { return Vec::new() };
        let groups = board.groups();
        let preview = self.group_fill.preview.as_ref();
        if preview.is_none() && !groups.values().any(|g| g.fill.is_some()) {
            return Vec::new();
        }
        let key: GeoKey = (board.revision(), self.camera.zoom.to_bits(), self.modes.overlay);
        let peer_preview = self.board_id.as_deref()
            .and_then(|id| self.sync.sessions.get(id))
            .is_some_and(|session| !session.remote_previews.is_empty());
        let mut cache = self.group_fill.cache.borrow_mut();
        if peer_preview || cache.as_ref().is_none_or(|(k, _)| *k != key) {
            *cache = Some((key, self.group_geometry(board)));
        }
        let geo = cache.as_ref().map(|(_, g)| g.as_slice()).unwrap_or_default();
        let mut out = Vec::new();
        for g in geo {
            let b = g.bounds;
            let color = match preview {
                Some((target, colour)) if *target == g.group => colour.as_deref().and_then(parse),
                _ => groups.get(&g.group).and_then(|x| x.fill.as_deref()).and_then(parse),
            };
            let Some(color) = color else { continue };
            out.push(FillRect {
                group: g.group.clone(),
                rect: [b[0] - PAD, b[1] - PAD, b[2] - b[0] + 2. * PAD, b[3] - b[1] + 2. * PAD],
                color,
                z: g.min_z.next_down(),
                depth: g.depth,
                radius: GROUP_RADIUS,
            });
        }
        out.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.depth.cmp(&b.depth)).then_with(|| a.group.cmp(&b.group)));
        out
    }

    /// Scan every visible grouped item and roll bounds and minimum z up the layout parents.
    fn group_geometry(&self, board: &crate::doc::Board) -> Vec<Geo> {
        let groups = board.groups();
        let zoom = self.camera.zoom;
        let mut acc: HashMap<String, Acc> = HashMap::new();
        let mut ids: HashSet<&str> = HashSet::new();
        let leaving: HashSet<String> = self.leaving_members().into_iter().map(|(id, _, _)| id).collect();
        for item in board.items() {
            let Some(group) = item.group.as_deref() else { continue };
            if leaving.contains(&item.id) {
                continue;
            }
            if !self.modes.shows(item) {
                continue;
            }
            let resolved = self.resolve_for_scene(item, zoom);
            let extent = crate::camera::item_extent(&resolved);
            if !extent.iter().all(|v| v.is_finite()) {
                continue;
            }
            ids.insert(group);
            acc.entry(group.to_owned()).or_insert(Acc::EMPTY).merge(Acc { bounds: Some(extent), min_z: item.z });
        }
        for (id, g) in groups {
            ids.insert(id);
            if let Some(parent) = g.parent.as_deref() {
                ids.insert(parent);
            }
        }
        let parent_of = |id: &str| groups.get(id).and_then(|g| g.parent.clone());
        let parents = layout_parents(&ids, &parent_of);
        let depth_of = |id: &str| {
            let mut depth = 0u32;
            let mut cur = id;
            while let Some(Some(p)) = parents.get(cur) {
                depth += 1;
                cur = p;
                if depth as usize > parents.len() {
                    break;
                }
            }
            depth
        };
        let mut order: Vec<(u32, String)> = parents.keys().map(|id| (depth_of(id), id.clone())).collect();
        order.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut depths: HashMap<&str, u32> = HashMap::with_capacity(order.len());
        for (depth, id) in &order {
            depths.insert(id.as_str(), *depth);
            if let Some(Some(parent)) = parents.get(id)
                && let Some(child) = acc.get(id).copied()
                && child.bounds.is_some()
            {
                acc.entry(parent.clone()).or_insert(Acc::EMPTY).merge(child);
            }
        }
        acc.into_iter()
            .filter_map(|(id, a)| {
                let depth = depths.get(id.as_str()).copied().unwrap_or(0);
                a.bounds.map(|bounds| Geo { group: id, bounds, min_z: a.min_z, depth })
            })
            .collect()
    }

    /// An item as the scene draws it: remote preview applied, bound connectors resolved, zoom-dependent size.
    fn resolve_for_scene<'a>(&'a self, item: &'a Node, zoom: f64) -> std::borrow::Cow<'a, Node> {
        use std::borrow::Cow;
        let item = self.render_item(item);
        if item.kind == ref_editor::Kind::Connector && (item.start_binding.is_some() || item.end_binding.is_some()) {
            let end = |id: &Option<String>| {
                id.as_deref().and_then(|id| self.render_item_by_id(id)).map(|n| crate::text::on_screen(&n, zoom).into_owned())
            };
            let (from, to) = (end(&item.start_binding), end(&item.end_binding));
            return Cow::Owned(crate::markup::resolve_connector_node(
                &item, from.as_ref(), to.as_ref(), crate::markup::connector_gap(zoom),
            ));
        }
        match item {
            Cow::Borrowed(b) => crate::text::on_screen(b, zoom),
            Cow::Owned(o) => Cow::Owned(crate::text::on_screen(&o, zoom).into_owned()),
        }
    }
}

/// Members to select when a press at `world` lands on an exposed fill rather than an item.
///
/// `hit` is the ordinary item hit at the same point. The fill wins when no item is drawn above it. Returns the
/// visible members of the outermost group, or `None` when the fill is not a target (no member). A fully locked group is still returned: the press selects it
/// and nothing moves.
pub(crate) fn fill_target(
    fills: &[FillRect],
    items: &[&Node],
    groups: &BTreeMap<String, ref_editor::Group>,
    world: [f64; 2],
    hit: Option<&Node>,
) -> Option<Vec<String>> {
    let fill = fills.iter().rev().find(|f| f.contains(world))?;
    if hit.is_some_and(|item| item.z >= fill.z) {
        return None;
    }
    let root = crate::doc::outermost_group_id(groups, &fill.group);
    let members: Vec<&&Node> = items
        .iter()
        .filter(|i| i.group.as_deref().is_some_and(|g| crate::doc::outermost_group_id(groups, g) == root))
        .collect();
    // A fully locked group still consumes the press (it selects, nothing moves), so an item under it stays put.
    (!members.is_empty()).then(|| members.iter().map(|i| i.id.clone()).collect())
}

/// Padded frame of each non-ink group's members that stay put, with the group's top z. Groups whose members all
/// move are left out (no frame to land in or leave).
fn drop_frames<'a>(board: &'a crate::doc::Board, moved: &HashSet<&str>) -> Vec<(&'a str, [f64; 4], f64)> {
    let groups = board.groups();
    let mut by_root: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
    for item in board.items() {
        if let Some(g) = item.group.as_deref() {
            by_root.entry(crate::doc::outermost_group_id(groups, g)).or_default().push(item);
        }
    }
    by_root
        .iter()
        .filter(|(root, _)| !root.starts_with(crate::attach::PREFIX))
        .filter_map(|(root, members)| {
            let rest: Vec<&Node> = members.iter().copied().filter(|m| !moved.contains(m.id.as_str()) && !m.hidden).collect();
            if rest.is_empty() {
                return None;
            }
            let f = crate::transform::group_frame(rest.iter().copied());
            let rect = [f.x - PAD, f.y - PAD, f.x + f.width + PAD, f.y + f.height + PAD];
            let top = members.iter().map(|m| m.z).fold(f64::NEG_INFINITY, f64::max);
            Some((*root, rect, top))
        })
        .collect()
}

/// The topmost frame containing `centre`.
fn pick_frame<'a>(frames: &[(&'a str, [f64; 4], f64)], centre: [f64; 2]) -> Option<(&'a str, [f64; 4])> {
    frames
        .iter()
        .filter(|(_, r, _)| centre[0] >= r[0] && centre[0] <= r[2] && centre[1] >= r[1] && centre[1] <= r[3])
        .max_by(|a, b| a.2.total_cmp(&b.2))
        .map(|(root, r, _)| (*root, *r))
}

/// Moved members (id, root, frame) whose centre is outside the padded frame of the other members of their group.
fn leaving_in(board: &crate::doc::Board, nodes: &[Node], frames: &[(&str, [f64; 4], f64)]) -> Vec<(String, String, [f64; 4])> {
    let groups = board.groups();
    nodes
        .iter()
        .filter(|n| !n.id.is_empty() && n.kind != ref_editor::Kind::Connector)
        .filter_map(|n| {
            let g = board.get(&n.id)?.group.as_deref()?;
            let root = crate::doc::outermost_group_id(groups, g);
            let (_, r, _) = frames.iter().find(|(fr, _, _)| *fr == root)?;
            let c = [n.x + n.width / 2., n.y + n.height / 2.];
            let inside = c[0] >= r[0] && c[0] <= r[2] && c[1] >= r[1] && c[1] <= r[3];
            (!inside).then(|| (n.id.clone(), root.to_owned(), *r))
        })
        .collect()
}

/// `dragOutOfGroups`: a moved member whose centre ends outside its group's padded frame (the other members'
/// bounds) leaves the group. Applied with the move, so it is one undo step. A group moved whole has no frame left
/// to leave and is untouched.
pub(crate) fn leave_groups(core: &Core, nodes: &mut [Node]) {
    if !crate::modes::setting(core, "dragOutOfGroups") || !core.caps.edit {
        return;
    }
    let Some(board) = core.board.as_ref() else { return };
    let moved: HashSet<&str> = nodes.iter().filter(|n| !n.id.is_empty()).map(|n| n.id.as_str()).collect();
    let frames = drop_frames(board, &moved);
    let leaving: HashSet<String> = leaving_in(board, nodes, &frames).into_iter().map(|(id, _, _)| id).collect();
    for node in nodes.iter_mut().filter(|n| leaving.contains(&n.id)) {
        node.group = None;
    }
}

/// `dragIntoGroups`: a moved item that belongs to no group and whose centre lands inside a group's padded frame
/// joins that group. Members change group only through `dragOutOfGroups`. Applied to the moved nodes before the single `Put`, so the
/// move and the membership change are one undo step. A group moved as a whole, attached ink groups, connectors
/// and one-member groups (no frame left to leave) are untouched.
pub(crate) fn drop_into_groups(core: &Core, nodes: &mut [Node]) {
    if !crate::modes::setting(core, "dragIntoGroups") || !core.caps.edit {
        return;
    }
    let Some(board) = core.board.as_ref() else { return };
    let moved: HashSet<&str> = nodes.iter().filter(|n| !n.id.is_empty()).map(|n| n.id.as_str()).collect();
    let frames = drop_frames(board, &moved);
    for node in nodes.iter_mut().filter(|n| !n.id.is_empty() && n.kind != ref_editor::Kind::Connector) {
        let Some(old) = board.get(&node.id) else { continue };
        if old.group.is_some() {
            continue;
        }
        let centre = [node.x + node.width / 2., node.y + node.height / 2.];
        if let Some((root, _)) = pick_frame(&frames, centre) {
            node.group = Some(root.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Core, Effect, Event, gesture, ui};
    use ref_editor::{Command, Group, Kind};

    fn rect(id: &str, group: Option<&str>, x: f64, y: f64, z: f64) -> Node {
        let mut n = crate::library::item(id, Kind::Rectangle, x, y);
        (n.width, n.height, n.z) = (100., 80., z);
        n.group = group.map(str::to_owned);
        n
    }

    fn group(parent: Option<&str>, fill: Option<&str>) -> Group {
        Group { name: String::new(), parent: parent.map(str::to_owned), fill: fill.map(str::to_owned), ..Default::default() }
    }

    fn core_with(items: Vec<Node>, groups: &[(&str, Group)]) -> Core {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        let board = crate::doc::Board::from_items("Fill", items, 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let groups = groups.iter().map(|(id, g)| ((*id).to_owned(), g.clone())).collect();
        let fx = core.commit_board(Command::PutGroups { groups });
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        core
    }

    fn send(core: &mut Core, event: Event) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(event, &state)
    }

    fn pointer(core: &Core, world: [f64; 2], clicks: u32) -> gesture::Pointer {
        gesture::Pointer {
            held: None,
            at: core.camera().to_screen(world), button: gesture::Button::Left, shift: false, alt: false,
            cmd: false, ctrl: false, clicks, space: false, pressure: None,
        }
    }

    fn drag(core: &mut Core, from: [f64; 2], to: [f64; 2]) {
        let (down, mv, up) = (pointer(core, from, 1), pointer(core, to, 1), pointer(core, to, 1));
        send(core, Event::PointerDown(down));
        send(core, Event::PointerMove(mv));
        send(core, Event::PointerUp(up));
    }

    fn click(core: &mut Core, world: [f64; 2], clicks: u32) {
        let p = pointer(core, world, clicks);
        send(core, Event::PointerDown(p.clone()));
        send(core, Event::PointerUp(p));
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    #[test]
    fn dropping_an_item_into_a_group_adds_it() {
        let items = vec![
            rect("a", Some("g"), 100., 100., 1.),
            rect("b", Some("g"), 300., 100., 2.),
            rect("c", None, 700., 500., 3.),
        ];
        let group_of = |core: &Core, id: &str| core.board().unwrap().get(id).unwrap().group.clone();
        let mut core = core_with(items.clone(), &[("g", group(None, Some("#ff0000")))]);
        let undo_before = core.board().unwrap().can_undo();
        drag(&mut core, [750., 540.], [250., 140.]);
        assert_eq!(group_of(&core, "c").as_deref(), Some("g"), "centre inside the frame joins the group");
        send(&mut core, Event::Run(crate::action::Action::Undo));
        assert_eq!(group_of(&core, "c"), None, "move and join are one undo step");
        assert_eq!(core.board().unwrap().get("c").unwrap().x, 700.);
        assert_eq!(core.board().unwrap().can_undo(), undo_before);

        // A drop outside every frame changes nothing; a member dragged far out stays in it.
        drag(&mut core, [750., 540.], [900., 700.]);
        assert_eq!(group_of(&core, "c"), None);
        send(&mut core, Event::Run(crate::action::Action::ClearSelection));
        drag(&mut core, [150., 140.], [150., 740.]);
        assert_eq!(group_of(&core, "a").as_deref(), Some("g"), "members never leave by dragging");
        assert_eq!(group_of(&core, "b").as_deref(), Some("g"));

        // Turned off, nothing changes membership.
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        send(&mut core, Event::Set("dragIntoGroups".into(), crate::settings::Value::Bool(false)));
        drag(&mut core, [750., 540.], [250., 140.]);
        assert_eq!(group_of(&core, "c"), None);
    }

    #[test]
    fn canvas_first_group_bar_offers_fill_lock_zoom_ungroup_and_the_drop_toggle_and_hides_while_dragging() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        // One member: no bar (rect is not text); the whole group: the group's own bar.
        core.selection = vec!["a".into()];
        assert!(core.panel(ui::Panel::Selection).is_none());
        core.selection = vec!["a".into(), "b".into()];
        let bar = core.panel(ui::Panel::Selection).unwrap();
        for id in ["sel:color:group:trigger", "sel:lock", "sel:group-zoom", "sel:ungroup", "sel:group-more:trigger"] {
            assert!(bar.find(id).is_some(), "{id}");
        }
        assert!(bar.find("sel:properties").is_none());

        assert!(bar.find("sel:drop-into-groups").is_some(), "rows exist inside the More menu");
        let click = |core: &mut Core, id: &str| send(core, Event::Ui(ui::Panel::Selection, id.into(), ui::Value::Click));
        // The menu rows are checkbox rows: the node carries the state (`checked`), mirrored by `selected` for the web.
        let checked = |core: &Core, id: &str| {
            let node = core.panel(ui::Panel::Selection).unwrap().find(id).unwrap().clone();
            let selected = matches!(node.widget, ui::Widget::Button { selected: true, .. });
            assert_eq!(node.checked, Some(selected), "{id}: checked mirrors selected");
            selected
        };
        click(&mut core, "sel:group-more:trigger");
        assert_eq!(core.popover_id(), Some("sel:group-more:popover"));
        assert!(crate::modes::setting(&core, "dragIntoGroups") && checked(&core, "sel:drop-into-groups"), "on by default");
        assert!(!crate::modes::setting(&core, "dragOutOfGroups") && !checked(&core, "sel:drag-out-of-groups"));
        click(&mut core, "sel:drop-into-groups");
        assert!(!crate::modes::setting(&core, "dragIntoGroups") && !checked(&core, "sel:drop-into-groups"));
        click(&mut core, "sel:drag-out-of-groups");
        assert!(crate::modes::setting(&core, "dragOutOfGroups") && checked(&core, "sel:drag-out-of-groups"));
        assert_eq!(core.popover_id(), Some("sel:group-more:popover"), "rows keep the menu open");
        click(&mut core, "sel:drop-into-groups");
        click(&mut core, "sel:drag-out-of-groups");
        click(&mut core, "sel:group-more:trigger");

        let before = core.camera();
        send(&mut core, Event::Viewport([0., 0., 800., 600.]));
        send(&mut core, Event::Ui(ui::Panel::Selection, "sel:group-zoom".into(), ui::Value::Click));
        assert_ne!(core.camera(), before, "zoom to group");

        // Every floating bar steps aside while any move / resize / rotate / modifier drag runs.
        let (down, mv) = (pointer(&core, [250., 140.], 1), pointer(&core, [300., 200.], 1));
        send(&mut core, Event::PointerDown(down));
        send(&mut core, Event::PointerMove(mv.clone()));
        assert!(core.panel(ui::Panel::Selection).is_none(), "hidden while the group is dragged");
        send(&mut core, Event::PointerUp(mv));
        assert!(core.panel(ui::Panel::Selection).is_some(), "back on release");

        send(&mut core, Event::Ui(ui::Panel::Selection, "sel:ungroup".into(), ui::Value::Click));
        assert!(core.board().unwrap().get("a").unwrap().group.is_none());
    }

    #[test]
    fn group_click_semantics_member_alone_empty_space_whole_group_and_a_member_click_narrows() {
        // No fill: the gap and padding are still the group's empty space.
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let mut core = core_with(items, &[("g", group(None, None))]);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let gap = [250., 140.];
        click(&mut core, [150., 140.], 1);
        assert_eq!(core.selection(), &["a".to_owned()], "one click on a member selects that member");
        click(&mut core, gap, 1);
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"], "empty group space selects the whole group");
        click(&mut core, [150., 140.], 1);
        assert_eq!(core.selection(), &["a".to_owned()], "a click on a member of the selected group narrows to it");

        // Shift adds and removes single members.
        let p = gesture::Pointer { shift: true, ..pointer(&core, [350., 140.], 1) };
        send(&mut core, Event::PointerDown(p.clone()));
        send(&mut core, Event::PointerUp(p));
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"]);

        // Dragging empty group space moves the whole group.
        core.selection.clear();
        drag(&mut core, gap, [290., 190.]);
        let board = core.board().unwrap();
        assert!(board.get("a").unwrap().x > 100. && board.get("b").unwrap().x > 300.);
    }

    #[test]
    fn radius_is_world_constant_clamped_and_drives_the_hit_test() {
        assert_eq!(PAD, 64.);
        let at = |rect: [f64; 4], radius: f64| FillRect { group: "g".into(), rect, color: 0, z: 0., depth: 0, radius };
        let big = at([0., 0., 1000., 1000.], GROUP_RADIUS);
        assert!(!big.contains([3., 3.]) && big.contains([40., 40.]) && big.contains([500., 0.5]));
        // A rectangle smaller than twice the radius clamps to half its side.
        let small = at([0., 0., 40., 40.], GROUP_RADIUS);
        assert!(!small.contains([2., 2.]) && small.contains([20., 20.]) && small.contains([20., 0.5]));
    }

    #[test]
    fn fill_rects_carry_the_world_radius_at_any_zoom() {
        let mut core = core_with(vec![rect("a", Some("g"), 0., 0., 1.)], &[("g", group(None, Some("#336699")))]);
        assert_eq!(core.group_fills()[0].radius, GROUP_RADIUS);
        core.camera.zoom = 0.1;
        assert_eq!(core.group_fills()[0].radius, GROUP_RADIUS);
    }

    #[test]
    fn drops_join_a_group_members_never_leave_and_the_frame_follows() {
        // g: a, b, c (frame x 100..500); h: d, e far below; loose: free item outside any group.
        let items = vec![
            rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 250., 100., 2.), rect("c", Some("g"), 400., 100., 3.),
            rect("d", Some("h"), 100., 600., 4.), rect("e", Some("h"), 250., 600., 5.),
            rect("x", None, 800., 100., 6.),
        ];
        let groups = [("g", group(None, Some("#ff0000"))), ("h", group(None, Some("#00ff00")))];
        let fill_of_g = |core: &Core| core.group_fills().into_iter().find(|f| f.group == "g").unwrap().rect;
        let run = |canvas_first: bool, into: bool, from: [f64; 2], to: [f64; 2]| {
            let mut core = core_with(items.clone(), &groups);
            let caps = crate::Capabilities::all();
            core.set_capabilities(if canvas_first { caps.with_canvas_first() } else { caps });
            send(&mut core, Event::Set("dragIntoGroups".into(), crate::settings::Value::Bool(into)));
            let before = fill_of_g(&core);
            let down = pointer(&core, from, 1);
            send(&mut core, Event::PointerDown(down));
            let mv = pointer(&core, to, 1);
            send(&mut core, Event::PointerMove(mv.clone()));
            (core, before, mv)
        };

        // A member dragged out toward h: the frame follows, no highlight, it stays in g on release.
        let (mut core, before, mv) = run(true, true, [150., 140.], [150., 640.]);
        assert_ne!(fill_of_g(&core), before, "frame follows the dragged member");
        assert_eq!(core.drop_highlight(), None);
        send(&mut core, Event::PointerUp(mv));
        assert_eq!(core.board().unwrap().get("a").unwrap().group.as_deref(), Some("g"));

        // A member dragged into empty space stays too.
        let (mut core, _, mv) = run(true, true, [150., 140.], [150., 400.]);
        assert_eq!(core.drop_highlight(), None);
        send(&mut core, Event::PointerUp(mv));
        assert_eq!(core.board().unwrap().get("a").unwrap().group.as_deref(), Some("g"));

        // A loose item dragged over h: h is outlined, it joins on release.
        let (mut core, _, mv) = run(true, true, [850., 140.], [150., 640.]);
        let (hl, dim) = core.drop_highlight().expect("h receives it");
        assert!(hl[1] > 500. && !dim, "{hl:?}");
        send(&mut core, Event::PointerUp(mv));
        assert_eq!(core.board().unwrap().get("x").unwrap().group.as_deref(), Some("h"));

        // dragIntoGroups off, or the web profile: no highlight, no join.
        for (cf, into) in [(true, false), (false, true)] {
            let (mut core, _, mv) = run(cf, into, [850., 140.], [150., 640.]);
            assert_eq!(core.drop_highlight(), None, "canvas_first {cf}, into {into}");
            send(&mut core, Event::PointerUp(mv));
            assert_eq!(core.board().unwrap().get("x").unwrap().group.is_some(), into, "canvas_first {cf}, into {into}");
        }
    }

    #[test]
    fn dragging_a_member_out_leaves_only_with_drag_out_on_and_the_frame_stays() {
        let items = vec![
            rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 250., 100., 2.), rect("c", Some("g"), 400., 100., 3.),
            rect("x", None, 800., 100., 4.),
        ];
        let groups = [("g", group(None, Some("#ff0000")))];
        let fill_of_g = |core: &Core| core.group_fills().into_iter().find(|f| f.group == "g").unwrap().rect;
        let group_of = |core: &Core, id: &str| core.board().unwrap().get(id).unwrap().group.clone();
        // (into, out) combinations; "a" dragged far below its group, "x" (loose) dragged into it.
        for (into, out) in [(false, false), (true, false), (false, true), (true, true)] {
            let setup = || {
                let mut core = core_with(items.clone(), &groups);
                core.set_capabilities(crate::Capabilities::all().with_canvas_first());
                send(&mut core, Event::Set("dragIntoGroups".into(), crate::settings::Value::Bool(into)));
                send(&mut core, Event::Set("dragOutOfGroups".into(), crate::settings::Value::Bool(out)));
                core
            };
            let mut core = setup();
            let before = fill_of_g(&core);
            let (down, mv) = (pointer(&core, [150., 140.], 1), pointer(&core, [150., 640.], 1));
            send(&mut core, Event::PointerDown(down));
            send(&mut core, Event::PointerMove(mv.clone()));
            if out {
                assert_eq!(fill_of_g(&core), [250. - PAD, 100. - PAD, 250. + 2. * PAD, 80. + 2. * PAD], "frame stays at b+c");
                let (_, dim) = core.drop_highlight().expect("leaving outline");
                assert!(dim, "dimmed while leaving");
            } else {
                assert_ne!(fill_of_g(&core), before, "frame follows when nothing leaves");
                assert!(core.drop_highlight().is_none_or(|(_, dim)| !dim));
            }
            send(&mut core, Event::PointerUp(mv));
            assert_eq!(group_of(&core, "a").is_none(), out, "into {into}, out {out}");
            if out {
                send(&mut core, Event::Run(crate::action::Action::Undo));
                assert_eq!(group_of(&core, "a").as_deref(), Some("g"), "leave and move are one undo step");
            }
            let mut core = setup();
            drag(&mut core, [850., 140.], [250., 140.]);
            assert_eq!(group_of(&core, "x").is_some(), into, "into {into}, out {out}");
        }
    }

    #[test]
    fn rects_pad_the_union_and_skip_empty_hidden_and_transparent() {
        let mut hidden = rect("h", Some("g"), 900., 900., 5.);
        hidden.hidden = true;
        let mut tilted = rect("t", Some("child"), 300., 300., 2.);
        tilted.rotation = 90.;
        let items = vec![rect("a", Some("g"), 100., 100., 1.), hidden, tilted, rect("z", Some("clear"), 0., 0., 1.)];
        let core = core_with(items, &[
            ("g", group(None, Some("#336699"))),
            ("child", group(Some("g"), None)),
            ("clear", group(None, Some("#ff000000"))),
            ("empty", group(None, Some("#00ff00"))),
        ]);
        let fills = core.group_fills();
        assert_eq!(fills.len(), 1, "{fills:?}");
        let f = &fills[0];
        assert_eq!(f.group, "g");
        assert_eq!(f.color, 0x3366_99ff);
        // Member a spans 100..200 x 100..180; the 90° child (100x80 at 300,300) spans 310..390 x 290..390 once rotated.
        assert_eq!(f.rect, [100. - PAD, 100. - PAD, 390. - 100. + 2. * PAD, 390. - 100. + 2. * PAD]);
        assert_eq!(f.z, 1f64.next_down());
    }

    #[test]
    fn merged_parent_cycle_terminates_with_stable_bounds() {
        let items = vec![rect("a", Some("a-group"), 0., 0., 1.), rect("b", Some("b-group"), 500., 0., 2.)];
        let plain = [("a-group", group(None, Some("#111111"))), ("b-group", group(None, Some("#222222")))];
        let mut left = core_with(items, &plain);
        // Two peers each make an independently valid parent edge; the merge forms A -> B -> A.
        let snapshot = left.board().unwrap().snapshot().unwrap();
        let mut right = crate::doc::Board::from_snapshot(&snapshot, 2).unwrap();
        let edge = |from: &str, to: &str| Command::PutGroups {
            groups: [(from.to_owned(), group(Some(to), Some("#111111")))].into(),
        };
        right.commit(edge("b-group", "a-group")).unwrap();
        let update = right.updates_since(&left.board().unwrap().version()).unwrap();
        left.commit_board(edge("a-group", "b-group"));
        left.board.as_mut().unwrap().import(&update).unwrap();
        let first = left.group_fills();
        assert_eq!(first.len(), 2);
        assert_eq!(first, left.group_fills());
        // The lowest ID (a-group) loses its parent edge for layout, so it becomes the root and covers both.
        let by = |id: &str| first.iter().find(|f| f.group == id).unwrap().clone();
        assert_eq!(by("a-group").rect, [-PAD, -PAD, 600. + 2. * PAD, 80. + 2. * PAD]);
        assert_eq!(by("b-group").rect, [500. - PAD, -PAD, 100. + 2. * PAD, 80. + 2. * PAD]);
        assert_eq!((by("a-group").depth, by("b-group").depth), (0, 1));
        // Picking uses the same root: a press in the gap moves both members, and the picker edits the root.
        left.selection.clear();
        drag(&mut left, [300., 40.], [340., 60.]);
        assert_eq!(sorted(left.selection().to_vec()), ["a", "b"]);
        let board = left.board().unwrap();
        assert_eq!((board.get("a").unwrap().x, board.get("b").unwrap().x), (40., 540.));
        assert_eq!(left.fill_picker_group().as_deref(), Some("a-group"));
        left.selection = vec!["b".into()];
        assert_eq!(left.single_member_group(), None, "both members share the one root");
    }

    #[test]
    fn geometry_is_scanned_once_per_revision_zoom_and_preview_only_recolours() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.)];
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        let first = core.group_fills();
        let key = core.group_fill.cache.borrow().as_ref().map(|(k, _)| *k).unwrap();
        core.group_fill.cache.borrow_mut().as_mut().unwrap().1[0].min_z = 7.;
        // A second call reuses the cached geometry (the poisoned z shows through).
        assert_eq!(core.group_fills()[0].z, 7f64.next_down());
        // A colour preview only recolours.
        core.group_fill.preview = Some(("g".into(), Some("#00ff00".into())));
        let previewed = core.group_fills();
        assert_eq!((previewed[0].z, previewed[0].color), (7f64.next_down(), 0x00ff_00ff));
        core.group_fill.preview = None;
        // A board edit changes the revision and rescans.
        let moved = ref_editor::Node { x: 150., ..core.board().unwrap().get("a").unwrap().clone() };
        core.commit_board(Command::Put { items: vec![moved] });
        let after = core.group_fills();
        assert_ne!(core.group_fill.cache.borrow().as_ref().map(|(k, _)| *k), Some(key));
        assert_eq!((after[0].z, after[0].rect[0]), (first[0].z, 150. - PAD));
    }

    #[test]
    fn context_click_on_a_fill_is_ignored_while_cropping_or_editing_text() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        core.selection = vec!["a".into()];
        core.crop_mode = true;
        let [sx, sy] = core.camera().to_screen([250., 140.]);
        send(&mut core, Event::Ui(ui::Panel::ContextMenu, format!("ctx:open:{sx:.0},{sy:.0}"), ui::Value::Click));
        assert_eq!(core.selection(), ["a"]);
    }

    #[test]
    fn exposed_fill_selects_and_moves_the_group_but_an_item_above_it_wins() {
        let mut note = rect("note", None, 230., 120., -5.);
        (note.width, note.height) = (40., 40.);
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.), note];
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        let gap = [250., 140.];
        // Press selects the whole group even over a note drawn below the fill.
        click(&mut core, gap, 1);
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"]);
        // Raised above the fill, the note wins the same point.
        let raised = ref_editor::Node { z: 10., ..core.board().unwrap().get("note").unwrap().clone() };
        core.commit_board(Command::Put { items: vec![raised] });
        click(&mut core, gap, 1);
        assert_eq!(core.selection(), ["note"]);
        // One member individually selected, then a drag on the exposed fill moves every member.
        core.selection = vec!["a".into()];
        drag(&mut core, [250., 100.], [290., 130.]);
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"]);
        let board = core.board().unwrap();
        assert_eq!((board.get("a").unwrap().x, board.get("a").unwrap().y), (140., 130.));
        assert_eq!((board.get("b").unwrap().x, board.get("b").unwrap().y), (340., 130.));
        assert_eq!(board.get("note").unwrap().x, 230.);
    }

    #[test]
    fn fill_is_no_target_for_other_tools_viewers_or_zero_alpha_and_a_locked_group_only_selects() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let gap = [250., 140.];
        let select_at = |core: &mut Core| {
            click(core, gap, 1);
            core.selection().to_vec()
        };
        let mut core = core_with(items.clone(), &[("g", group(None, Some("#ff0000")))]);
        send(&mut core, Event::Run(crate::action::Action::Tool(crate::tool::Tool::Hand)));
        assert!(select_at(&mut core).is_empty());
        send(&mut core, Event::Run(crate::action::Action::Tool(crate::tool::Tool::Select)));
        core.set_capabilities(crate::Capabilities::viewer());
        assert!(select_at(&mut core).is_empty());
        let mut locked = items.clone();
        locked.iter_mut().for_each(|n| n.locked = true);
        let mut core = core_with(locked, &[("g", group(None, Some("#ff0000")))]);
        // The press is consumed: the locked group is selected but nothing moves.
        assert_eq!(sorted(select_at(&mut core)), ["a", "b"]);
        drag(&mut core, gap, [290., 170.]);
        assert_eq!(core.board().unwrap().get("a").unwrap().x, 100.);
        let mut core = core_with(items, &[("g", group(None, Some("#ff000000")))]);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        assert!(core.group_fills().is_empty());
        // No fill to hit, but the gap is still the group's empty space and selects the group.
        assert_eq!(sorted(select_at(&mut core)), ["a", "b"]);
    }

    #[test]
    fn double_click_and_context_click_on_a_fill_target_the_group() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        let gap = [250., 140.];
        click(&mut core, gap, 2);
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"]);
        assert!(!core.editing_text);
        core.selection = vec!["a".into()];
        let [sx, sy] = core.camera().to_screen(gap);
        send(&mut core, Event::Ui(ui::Panel::ContextMenu, format!("ctx:open:{sx:.0},{sy:.0}"), ui::Value::Click));
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"]);
        assert!(core.context_menu_open());
    }

    #[test]
    fn double_click_on_fill_and_enter_on_selected_group_zoom_to_it_and_restore() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let mut core = core_with(items, &[("g", group(None, Some("#ff0000")))]);
        send(&mut core, Event::Viewport([0., 0., 800., 600.]));
        let before = core.camera();
        let gap = [250., 140.];
        click(&mut core, gap, 1);
        click(&mut core, gap, 2);
        let zoomed = core.camera();
        assert_ne!(zoomed, before, "double-click on the fill zooms to the group");
        assert_eq!(sorted(core.selection().to_vec()), ["a", "b"]);
        let gap = [250., 140.];
        click(&mut core, gap, 1);
        click(&mut core, gap, 2);
        assert_eq!(core.camera(), before, "second double-click restores");

        core.selection = vec!["a".into(), "b".into()];
        send(&mut core, Event::Run(crate::action::Action::EditText));
        assert_eq!(core.camera(), zoomed, "Enter on a selected group zooms to it");
        send(&mut core, Event::Run(crate::action::Action::EditText));
        assert_eq!(core.camera(), before, "second Enter restores");
    }

    #[test]
    fn fill_only_undo_and_redo_request_a_frame() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.)];
        let mut core = core_with(items, &[("g", group(None, None))]);
        let fx = core.commit_board(Command::PutGroups { groups: [("g".to_owned(), group(None, Some("#ff0000")))].into() });
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert_eq!(core.group_fills().len(), 1);
        for (action, fills) in [(crate::action::Action::Undo, 0), (crate::action::Action::Redo, 1)] {
            let fx = send(&mut core, Event::Run(action));
            assert!(fx.contains(&Effect::View), "{action:?}: {fx:?}");
            assert_eq!(core.group_fills().len(), fills, "{action:?}");
        }
    }

    #[test]
    fn rounded_corner_outside_the_radius_misses() {
        const RADIUS: f64 = 12.;
        let f = FillRect { group: "g".into(), rect: [0., 0., 100., 80.], color: 0, z: 0., depth: 0, radius: RADIUS };
        assert!(f.contains([50., 40.]) && f.contains([RADIUS, 0.5]) && f.contains([0.5, RADIUS]));
        assert!(!f.contains([0.5, 0.5]), "square corner must miss");
        assert!(!f.contains([99.5, 79.5]));
        assert!(f.contains([RADIUS * 0.3 + 1.5, RADIUS * 0.3 + 1.5]) == (2. * (RADIUS - RADIUS * 0.3 - 1.5).powi(2) <= RADIUS * RADIUS));
    }

    fn new_group_fill_after(prior: Option<Option<&str>>) -> Option<String> {
        let items = vec![rect("a", None, 0., 0., 1.), rect("b", None, 300., 0., 2.)];
        let mut core = core_with(items, &[("old", group(None, Some("#123456")))]);
        if let Some(pick) = prior {
            core.remember_group_fill(pick);
        }
        core.selection = vec!["a".into(), "b".into()];
        crate::ops::group(&mut core, false);
        let board = core.board().unwrap();
        let id = board.get("a").unwrap().group.clone().expect("grouped");
        assert_eq!(board.groups()["old"].fill.as_deref(), Some("#123456"), "existing groups keep their fill");
        board.groups()[&id].fill.clone()
    }

    #[test]
    fn new_group_gets_the_default_then_the_remembered_pick_or_no_fill() {
        assert_eq!(new_group_fill_after(None).as_deref(), Some(DEFAULT_FILL));
        assert_eq!(new_group_fill_after(Some(Some("#aa5500"))).as_deref(), Some("#aa5500"));
        assert_eq!(new_group_fill_after(Some(None)), None);
    }

    #[test]
    fn picking_a_group_colour_or_no_fill_is_remembered() {
        let mut core = core_with(vec![rect("a", Some("g"), 0., 0., 1.)], &[("g", group(None, Some("#ff0000")))]);
        crate::panels::selection::commit_group_fill(&mut core, "g", Some("#00FF00".into()));
        assert_eq!(core.new_group_fill().as_deref(), Some("#00ff00"));
        crate::panels::selection::commit_group_fill(&mut core, "g", None);
        assert_eq!(core.new_group_fill(), None);
    }

    fn ui(core: &mut Core, id: &str, value: ui::Value) -> Vec<Effect> {
        send(core, Event::Ui(ui::Panel::Selection, id.into(), value))
    }

    fn bucket(core: &mut Core) -> Option<ui::Node> {
        core.panel(ui::Panel::Selection)?.find("sel:color:group:popover").cloned()
    }

    fn is_open(core: &mut Core) -> bool {
        bucket(core).is_some_and(|n| matches!(n.widget, ui::Widget::Popover { open: true, .. }))
    }

    fn fill_of(core: &Core, group: &str) -> Option<String> {
        core.board().unwrap().groups().get(group).and_then(|g| g.fill.clone())
    }

    fn named(name: &str) -> Group {
        Group { name: name.into(), parent: None, fill: None, ..Default::default() }
    }

    #[test]
    fn bucket_shows_for_a_whole_group_only_and_is_disabled_when_a_member_is_locked() {
        let mk = |locked| {
            let mut c = rect("c", Some("g"), 500., 100., 3.);
            c.locked = locked;
            vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.), c]
        };
        let mut core = core_with(mk(false), &[("g", named("N"))]);
        core.selection = vec!["a".into(), "b".into(), "c".into()];
        assert!(bucket(&mut core).is_some());
        core.selection = vec!["a".into(), "b".into()];
        assert!(bucket(&mut core).is_none());
        let mut core = core_with(mk(true), &[("g", named("N"))]);
        core.selection = vec!["a".into(), "b".into(), "c".into()];
        let node = bucket(&mut core).unwrap();
        let ui::Widget::Popover { trigger, .. } = node.widget else { panic!() };
        assert!(matches!(trigger.widget, ui::Widget::SwatchButton { disabled: true, .. }));
        assert!(ui(&mut core, "sel:color:group:popover", ui::Value::Click).is_empty());
        assert!(core.popover.is_none());
    }

    #[test]
    fn picker_previews_without_a_commit_commits_once_and_undoes_with_a_frame() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.)];
        let mut core = core_with(items, &[("g", named("N"))]);
        core.selection = vec!["a".into(), "b".into()];
        ui(&mut core, "sel:color:group:popover", ui::Value::Click);
        assert!(is_open(&mut core));
        let rev = core.board().unwrap().revision();
        ui(&mut core, "sel:color:group:sv", ui::Value::Point(0.2, 0.8));
        let first = core.fill_shown("g");
        ui(&mut core, "sel:color:group:sv", ui::Value::Point(0.7, 0.3));
        assert_ne!(core.fill_shown("g"), first);
        assert_eq!(core.group_fills().len(), 1);
        assert_eq!((core.board().unwrap().revision(), fill_of(&core, "g")), (rev, None));
        // Closing (Escape and dismissal clear the popover) drops the preview.
        let fx = ui(&mut core, "sel:color:group:close", ui::Value::Click);
        assert!(fx.contains(&Effect::View));
        assert!(core.group_fills().is_empty());
        // Reopen: the committed colour shows; end-drag commits once and keeps name and parent.
        ui(&mut core, "sel:color:group:popover", ui::Value::Click);
        ui(&mut core, "sel:color:group:sv", ui::Value::Point(0.7, 0.3));
        let want = core.fill_shown("g");
        ui(&mut core, "sel:color:group:commit", ui::Value::Click);
        let got = core.board().unwrap().groups()["g"].clone();
        assert_eq!((got.name.as_str(), got.parent, got.fill), ("N", None, Some(want.clone())));
        assert!(core.group_fill.preview.is_none());
        ui(&mut core, "sel:color:group:close", ui::Value::Click);
        for (action, fill) in [(crate::action::Action::Undo, None), (crate::action::Action::Redo, Some(want))] {
            let fx = send(&mut core, Event::Run(action));
            assert!(fx.contains(&Effect::View), "{action:?}: {fx:?}");
            assert!(fx.iter().all(|e| !matches!(e, Effect::Items { changed, deleted } if !changed.is_empty() || !deleted.is_empty())));
            assert_eq!(fill_of(&core, "g"), fill, "{action:?}");
            assert_eq!(core.group_fills().len(), usize::from(fill_of(&core, "g").is_some()));
        }
    }

    #[test]
    fn switching_target_during_a_preview_drops_it_and_the_next_commit_hits_the_new_group() {
        let items = vec![
            rect("a", Some("g"), 100., 100., 1.), rect("b", Some("g"), 300., 100., 2.),
            rect("c", Some("h"), 100., 400., 3.), rect("d", Some("h"), 300., 400., 4.),
        ];
        let mut core = core_with(items, &[("g", named("G")), ("h", named("H"))]);
        core.selection = vec!["a".into(), "b".into()];
        ui(&mut core, "sel:color:group:popover", ui::Value::Click);
        ui(&mut core, "sel:color:group:sv", ui::Value::Point(0.2, 0.8));
        assert!(core.group_fill.preview.is_some());
        core.selection = vec!["c".into(), "d".into()];
        ui(&mut core, "sel:noop", ui::Value::Click);
        assert!(core.group_fill.preview.is_none() && core.group_fills().is_empty());
        assert!(is_open(&mut core));
        ui(&mut core, "sel:color:group", ui::Value::Text("#112233".into()));
        assert_eq!((fill_of(&core, "g"), fill_of(&core, "h")), (None, Some("#112233".into())));
    }

    #[test]
    fn context_menu_sets_and_clears_the_fill_of_a_one_visible_member_group() {
        let items = vec![rect("a", Some("g"), 100., 100., 1.), rect("z", None, 600., 100., 2.)];
        let mut core = core_with(items, &[("g", named("N"))]);
        let [sx, sy] = core.camera().to_screen([150., 140.]);
        send(&mut core, Event::Ui(ui::Panel::ContextMenu, format!("ctx:open:{sx:.0},{sy:.0}"), ui::Value::Click));
        assert_eq!(core.selection(), ["a"]);
        assert!(core.panel(ui::Panel::ContextMenu).unwrap().find("ctx:group-fill").is_some());
        send(&mut core, Event::Ui(ui::Panel::ContextMenu, "ctx:group-fill".into(), ui::Value::Click));
        assert!(is_open(&mut core));
        ui(&mut core, "sel:color:group", ui::Value::Text("#336699".into()));
        assert_eq!(fill_of(&core, "g").as_deref(), Some("#336699"));
        ui(&mut core, "sel:color:group:trigger", ui::Value::Click);
        ui(&mut core, "sel:color:group", ui::Value::Text(String::new()));
        assert_eq!(fill_of(&core, "g"), None);
        // An item outside any group, or a group of two visible members, gets no entry.
        core.selection = vec!["z".into()];
        assert!(core.single_member_group().is_none());
    }
}

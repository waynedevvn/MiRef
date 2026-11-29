use std::collections::{HashMap, HashSet};
use crate::protocol::{Content, Error, Frame, Header, Node, Op, Transform, MAX_NODES};

fn is_leaf_chrome_content(content: &Content) -> bool {
    match content {
        Content::Empty | Content::Grid(_) | Content::Graphics(_) => true,
        Content::Image(_) | Content::Text(_) | Content::Particles(_) => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds { pub min: [f64; 2], pub max: [f64; 2] }
impl Bounds {
    pub fn rect(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { min: [x.min(x+w), y.min(y+h)], max: [x.max(x+w), y.max(y+h)] }
    }
    pub fn transformed(self, t: Transform) -> Self {
        let points = [t.point(self.min[0], self.min[1]), t.point(self.max[0], self.min[1]),
            t.point(self.min[0], self.max[1]), t.point(self.max[0], self.max[1])];
        let mut result = Self { min: [f64::INFINITY; 2], max: [f64::NEG_INFINITY; 2] };
        for p in points { for (i, v) in p.iter().enumerate() { result.min[i] = result.min[i].min(*v); result.max[i] = result.max[i].max(*v); } }
        result
    }
    pub fn intersects(self, rhs: Self) -> bool {
        self.min[0] <= rhs.max[0] && self.max[0] >= rhs.min[0] && self.min[1] <= rhs.max[1] && self.max[1] >= rhs.min[1]
    }
}

pub struct Entry { pub node: Node, pub content: Content, pub revision: u64 }
pub struct Scene {
    pub nodes: HashMap<u32, Entry>,
    pub header: Option<Header>,
    order: Vec<u32>,
    parents: HashMap<u32, Vec<u32>>,
    pub structure_revision: u64,
    pub revision: u64,
    pub content_revision: u64,
    /// The most recently moved group gets its own GPU camera. This also works
    /// when the world is nested below the stage and worksheet containers.
    pub camera: Option<u32>,
}
impl Default for Scene {
    fn default() -> Self { Self { nodes: HashMap::new(), header: None, order: Vec::new(),
        parents: HashMap::new(), structure_revision: 0, revision: 0, content_revision: 0, camera: None } }
}
impl Scene {
    /// Graph changes are validated before mutating retained state. Dangling parents are
    /// allowed (a later packet can create them); cycles and unbounded depth are not.
    pub fn apply(&mut self, frame: Frame) -> Result<(), Error> {
        let structural = frame.ops.iter().any(|op| match op {
            Op::Reset | Op::Remove(_) => true,
            Op::Node(n) => self.nodes.get(&n.id).is_none_or(|e| e.node.parent != n.parent || e.node.z != n.z || e.node.order != n.order),
            _ => false,
        });
        if structural {
            let mut graph: HashMap<u32, u32> = self.nodes.iter().map(|(&id,e)| (id,e.node.parent)).collect();
            let mut children = self.parents.clone();
            for op in &frame.ops {
                match op {
                    Op::Reset => { graph.clear(); children.clear(); }
                    Op::Node(n) => {
                        if let Some(old) = graph.insert(n.id, n.parent) {
                            if let Some(list) = children.get_mut(&old) { list.retain(|id| *id != n.id); }
                        }
                        children.entry(n.parent).or_default().push(n.id);
                    }
                    Op::Remove(id) => {
                        let mut pending = vec![*id];
                        let mut removed = HashSet::new();
                        while let Some(id) = pending.pop() {
                            if !removed.insert(id) { continue; }
                            graph.remove(&id);
                            if let Some(list) = children.remove(&id) { pending.extend(list); }
                        }
                    }
                    _ => {}
                }
            }
            if graph.len() > MAX_NODES { return Err(Error("Too many retained canvas nodes")); }
            let mut depths: HashMap<u32, usize> = HashMap::new();
            for &id in graph.keys() {
                let mut current = id;
                let mut chain = Vec::new();
                let mut visiting = HashSet::new();
                while current != 0 && graph.contains_key(&current) && !depths.contains_key(&current) {
                    if !visiting.insert(current) { return Err(Error("Canvas parent cycle")); }
                    chain.push(current);
                    if chain.len() > 256 { return Err(Error("Canvas tree is too deep")); }
                    current = graph[&current];
                }
                let mut depth = *depths.get(&current).unwrap_or(&0);
                for node in chain.into_iter().rev() {
                    depth += 1;
                    if depth > 256 { return Err(Error("Canvas tree is too deep")); }
                    depths.insert(node, depth);
                }
            }
        }
        self.revision = self.revision.wrapping_add(1);
        let theme_changed = self.header.as_ref().is_some_and(|h| (h.flags & 2) != (frame.header.flags & 2));
        let mut content_changed = structural || theme_changed;
        for op in frame.ops {
            match op {
                Op::Reset => { self.nodes.clear(); self.parents.clear(); }
                Op::Remove(id) => {
                    let mut stack = vec![id];
                    while let Some(id) = stack.pop() {
                        if let Some(entry) = self.nodes.remove(&id) {
                            if let Some(list) = self.parents.get_mut(&entry.node.parent) { list.retain(|n| *n != id); if list.is_empty() { self.parents.remove(&entry.node.parent); } }
                        }
                        if let Some(children) = self.parents.remove(&id) { stack.extend(children); }
                    }
                }
                Op::Node(node) => {
                    if let Some(entry) = self.nodes.get_mut(&node.id) {
                        if entry.node == node { continue; }
                        if entry.node.parent != node.parent {
                            if let Some(list) = self.parents.get_mut(&entry.node.parent) { list.retain(|id| *id != node.id); if list.is_empty() { self.parents.remove(&entry.node.parent); } }
                            self.parents.entry(node.parent).or_default().push(node.id);
                        }
                        let group_transform = node.parent == entry.node.parent && node.kind == 0 && entry.node.kind == 0
                            && entry.node.visible == node.visible && entry.node.alpha == node.alpha && entry.node.tint == node.tint
                            && entry.node.z == node.z && entry.node.order == node.order;
                        if group_transform && entry.node.transform != node.transform && node.parent != 0 && self.camera != Some(node.id) {
                            self.camera = Some(node.id); content_changed = true;
                        }
                        if !group_transform {
                            let leaf_chrome = node.parent == 0
                                && self.camera != Some(node.id)
                                && self.parents.get(&node.id).is_none_or(|c| c.is_empty())
                                && is_leaf_chrome_content(&entry.content);
                            entry.revision = self.revision;
                            if !leaf_chrome { content_changed = true; }
                        }
                        entry.node = node;
                    } else {
                        self.parents.entry(node.parent).or_default().push(node.id);
                        self.nodes.insert(node.id, Entry { node, content: Content::Empty, revision: self.revision });
                    }
                }
                Op::Content(id, content) => {
                    if let Some(entry) = self.nodes.get_mut(&id) {
                        if entry.content == content { continue; }
                        let leaf_chrome = entry.node.parent == 0
                            && self.camera != Some(id)
                            && self.parents.get(&id).is_none_or(|c| c.is_empty())
                            && is_leaf_chrome_content(&entry.content)
                            && is_leaf_chrome_content(&content);
                        entry.content = content;
                        entry.revision = self.revision;
                        if !leaf_chrome { content_changed = true; }
                    }
                }
            }
        }
        self.header = Some(frame.header);
        if self.camera.is_some_and(|id| self.nodes.get(&id).is_none_or(|entry| entry.node.kind != 0)) { self.camera = None; }
        if content_changed { self.content_revision = self.revision; }
        if structural { self.rebuild_order(); }
        Ok(())
    }
    /// True when `id` is a standalone root node with no children and only screen-space chrome
    /// (`Empty`, `Grid`, or `Graphics`). Updating such a node refreshes only its own batch
    /// without bumping `content_revision` or triggering a full scene rebuild.
    pub fn is_leaf_chrome(&self, id: u32) -> bool {
        let Some(entry) = self.nodes.get(&id) else { return false; };
        entry.node.parent == 0
            && self.camera != Some(id)
            && self.parents.get(&id).is_none_or(|children| children.is_empty())
            && is_leaf_chrome_content(&entry.content)
    }
    fn rebuild_order(&mut self) {
        for children in self.parents.values_mut() {
            children.sort_unstable_by(|a,b| {
                let a = &self.nodes[a].node;
                let b = &self.nodes[b].node;
                a.z.total_cmp(&b.z).then(a.order.cmp(&b.order)).then(a.id.cmp(&b.id))
            });
        }
        self.order.clear();
        let mut pending: Vec<u32> = self.parents.get(&0).into_iter().flatten().rev().copied().collect();
        while let Some(id) = pending.pop() {
            self.order.push(id);
            if let Some(children) = self.parents.get(&id) { pending.extend(children.iter().rev().copied()); }
        }
        self.structure_revision = self.structure_revision.wrapping_add(1);
    }
    pub fn draw_order(&self) -> &[u32] { &self.order }
    pub fn roots(&self) -> &[u32] { self.parents.get(&0).map_or(&[],|roots| roots.as_slice()) }
    pub fn world(&self, id: u32) -> Option<(Transform, f32, u32)> {
        let mut chain = Vec::new();
        let mut current = id;
        while current != 0 {
            let node = &self.nodes.get(&current)?.node;
            if !node.visible { return None; }
            chain.push(node);
            current = node.parent;
        }
        let mut transform = Transform::IDENTITY;
        let mut alpha = 1.;
        let mut tint = [1f32; 4];
        for n in chain.into_iter().rev() {
            transform = transform.then(n.transform);
            alpha *= n.alpha;
            for (i, v) in tint.iter_mut().enumerate() { *v *= ((n.tint >> (24-i*8)) & 255) as f32/255.; }
        }
        let color = tint.into_iter().fold(0u32, |c, v| (c << 8) | (v*255.).round() as u32);
        Some((transform, alpha, color))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{decode, packet};
    fn node(id: u32, parent: u32, z: f64) -> Node {
        Node { id, parent, kind: 0, visible: true, z, order: id, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX }
    }
    fn frame(ops: Vec<Op>) -> Frame { let mut f = decode(&packet(&[])).unwrap(); f.ops = ops; f }
    #[test]
    fn retains_sort_order_and_does_not_flatten_camera_updates() {
        let mut scene = Scene::default();
        scene.apply(frame(vec![Op::Node(node(1,0,0.)),Op::Node(node(2,1,2.)),Op::Node(node(3,1,1.))])).unwrap();
        assert_eq!(scene.draw_order(), &[1,3,2]);
        let revision = scene.structure_revision;
        let geometry_revision = scene.nodes[&1].revision;
        let content_revision = scene.content_revision;
        let mut camera = node(1,0,0.); camera.transform.0[4] = -1e12;
        scene.apply(frame(vec![Op::Node(camera)])).unwrap();
        assert_eq!(scene.structure_revision, revision);
        assert_eq!(scene.nodes[&1].revision, geometry_revision);
        assert_eq!(scene.content_revision, content_revision);
    }
    #[test]
    fn cycle_rejection_is_atomic_and_subtree_removal_is_complete() {
        let mut scene = Scene::default();
        scene.apply(frame(vec![Op::Node(node(1,0,0.)),Op::Node(node(2,1,0.)),Op::Node(node(3,2,0.))])).unwrap();
        assert!(scene.apply(frame(vec![Op::Node(node(1,3,0.))])).is_err());
        assert_eq!(scene.nodes[&1].node.parent, 0);
        scene.apply(frame(vec![Op::Remove(2)])).unwrap();
        assert_eq!(scene.draw_order(), &[1]);
        assert_eq!(scene.nodes.len(), 1);
    }
    #[test]
    fn reparent_then_remove_does_not_delete_moved_child() {
        let mut scene = Scene::default();
        scene.apply(frame(vec![Op::Node(node(1,0,0.)),Op::Node(node(2,1,0.))])).unwrap();
        scene.apply(frame(vec![Op::Node(node(2,0,0.)),Op::Remove(1)])).unwrap();
        assert_eq!(scene.draw_order(), &[2]);
    }
    #[test]
    fn double_precision_transform_cancels_large_camera_translation() {
        let camera = Transform([0.001,0.,0.,0.001,-1e9,-1e9]);
        let local = Transform([1.,0.,0.,1.,1e12+0.25,1e12+0.5]);
        let result = camera.then(local).point(0.,0.);
        assert!((result[0]-0.00025).abs() < 1e-7);
        assert!((result[1]-0.0005).abs() < 1e-7);
    }
    #[test]
    fn nested_world_updates_only_the_camera_after_first_move() {
        let mut scene = Scene::default();
        scene.apply(frame(vec![Op::Node(node(1,0,0.)),Op::Node(node(2,1,0.)),Op::Node(node(3,2,0.))])).unwrap();
        let mut world = node(2,1,0.); world.transform.0[4] = 10.;
        scene.apply(frame(vec![Op::Node(world.clone())])).unwrap();
        assert_eq!(scene.camera,Some(2));
        let revision = scene.content_revision;
        world.transform.0[4] = 20.;
        scene.apply(frame(vec![Op::Node(world)])).unwrap();
        assert_eq!(scene.content_revision,revision);
        assert_eq!(scene.world(3).unwrap().0.0[4],20.);
    }
    #[test]
    fn leaf_chrome_and_unchanged_nodes_do_not_bump_content_revision() {
        use crate::protocol::{Draw, Geometry, Grid};
        let mut scene = Scene::default();
        let world = node(1, 0, 0.);
        let grid = Node { id: 2, parent: 0, kind: 4, visible: true, z: -3., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX };
        let sheet = Node { id: 4, parent: 0, kind: 1, visible: true, z: -2., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX };
        let sel = Node { id: 3, parent: 0, kind: 1, visible: false, z: 2., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX };
        let item = Node { id: 16, parent: 1, kind: 1, visible: true, z: 0., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX };
        scene.apply(frame(vec![
            Op::Node(world.clone()),
            Op::Node(grid.clone()),
            Op::Content(2, Content::Grid(Grid { style: 1, size: [1280., 800.], spacing: 32., offset: [0., 0.] })),
            Op::Node(sheet.clone()),
            Op::Content(4, Content::Graphics(vec![Draw { geometry: Geometry::Rect([0., 0., 500., 400.]), fill: 0xffffffff, stroke: 0, stroke_width: 0. }])),
            Op::Node(sel.clone()),
            Op::Node(item),
        ])).unwrap();
        assert!(scene.is_leaf_chrome(2));
        assert!(scene.is_leaf_chrome(4));
        assert!(scene.is_leaf_chrome(3));
        assert!(!scene.is_leaf_chrome(1));
        assert!(!scene.is_leaf_chrome(16));
        let rev = scene.content_revision;
        let sheet_rev = scene.nodes[&4].revision;
        let sel_rev = scene.nodes[&3].revision;

        // Camera pan/zoom updates WORLD transform, GRID offset, SHEET rects, and resends unchanged SELECTION.
        let mut moved_world = world;
        moved_world.transform = Transform([2., 0., 0., 2., -120., 45.]);
        scene.apply(frame(vec![
            Op::Node(moved_world),
            Op::Content(2, Content::Grid(Grid { style: 1, size: [1280., 800.], spacing: 64., offset: [12., 18.] })),
            Op::Node(sheet),
            Op::Content(4, Content::Graphics(vec![Draw { geometry: Geometry::Rect([10., 20., 800., 600.]), fill: 0xffffffff, stroke: 0, stroke_width: 0. }])),
            Op::Node(sel),
        ])).unwrap();
        assert_eq!(scene.content_revision, rev, "camera-driven grid/sheet/unchanged-selection must not bump content_revision");
        assert_ne!(scene.nodes[&4].revision, sheet_rev, "changed leaf chrome still bumps its own entry revision");
        assert_eq!(scene.nodes[&3].revision, sel_rev, "identical Op::Node must be a no-op");

        // Flipping header dark-theme flag bumps content_revision (Grid fill depends on header.flags & 2).
        let mut dark = frame(vec![]);
        dark.header.flags = 2;
        scene.apply(dark).unwrap();
        assert_ne!(scene.content_revision, rev, "dark-theme flag change must trigger a full rebuild");
    }

    #[test]
    fn hiding_rotated_selection_and_showing_rect_selection_only_refresh_the_leaf() {
        use crate::protocol::{Draw, Geometry, Subpath};

        let mut scene = Scene::default();
        let selection = Node { kind: 1, ..node(3, 0, 2.) };
        let path = Draw {
            geometry: Geometry::Path {
                holes: false,
                paths: vec![Subpath { closed: true, points: vec![[0., 0.], [10., 0.], [10., 10.]] }],
            },
            fill: 0, stroke: 0xff0000ff, stroke_width: 1.5,
        };
        scene.apply(frame(vec![
            Op::Node(selection.clone()),
            Op::Content(3, Content::Graphics(vec![path])),
        ])).unwrap();
        assert!(scene.is_leaf_chrome(3), "rotated selection must start with a refreshable batch");
        let revision = scene.content_revision;

        scene.apply(frame(vec![Op::Node(Node { visible: false, ..selection.clone() })])).unwrap();
        assert_eq!(scene.content_revision, revision, "hiding rotated selection rebuilt the scene");
        assert_eq!(scene.nodes[&3].revision, scene.revision);
        assert!(scene.world(3).is_none());
        assert!(scene.is_leaf_chrome(3), "hidden selection must retain its refreshable batch");

        let rect = Draw { geometry: Geometry::Rect([0., 0., 10., 10.]), fill: 0, stroke: 0xff0000ff, stroke_width: 1.5 };
        scene.apply(frame(vec![
            Op::Node(selection),
            Op::Content(3, Content::Graphics(vec![rect])),
        ])).unwrap();
        assert_eq!(scene.content_revision, revision, "showing rect selection rebuilt the scene");
        assert_eq!(scene.nodes[&3].revision, scene.revision);
    }
}

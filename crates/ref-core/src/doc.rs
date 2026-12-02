//! Board document state with committed items and a non-history preview layer.
use anyhow::{anyhow, Result};
use ref_editor::{Command, Editor, Group, Node};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BOARD_ID: AtomicU64 = AtomicU64::new(1);

/// Resolve the outermost ancestor group ID for `group_id` (missing entry = top-level group).
///
/// A merged parent cycle loses the parent edge of its lowest group ID, so every group in or leading into the cycle
/// resolves to that ID. Painting (`group_fill::layout_parents`) uses the same rule.
pub(crate) fn outermost_group_id<'a>(groups: &'a BTreeMap<String, Group>, group_id: &'a str) -> &'a str {
    let mut cur = group_id;
    let mut path: Vec<&'a str> = Vec::new();
    while let Some(parent) = groups.get(cur).and_then(|g| g.parent.as_deref()) {
        path.push(cur);
        if let Some(at) = path.iter().position(|s| *s == parent) {
            return path[at..].iter().copied().min().unwrap_or(parent);
        }
        cur = parent;
    }
    cur
}

/// Resolve a selection of one outermost group, with all visible members selected.
///
/// Requires `selection.len() >= 2` so a single-item selection (including drilling into a member or
/// a 2-member group with one hidden member, consistent with `Move`) transforms as an individual item.
pub(crate) fn selected_group<'a>(
    groups: &BTreeMap<String, Group>,
    visible: &[&'a Node],
    unshown: &[&Node],
    selection: &[String],
) -> Option<Vec<&'a Node>> {
    if selection.len() < 2 {
        return None;
    }
    let first = visible.iter().chain(unshown).find(|item| item.id == selection[0])?;
    let root = outermost_group_id(groups, first.group.as_deref()?);
    let in_group = |item: &&Node| {
        item.group.as_deref().is_some_and(|id| outermost_group_id(groups, id) == root)
    };
    let members: Vec<_> = visible.iter().copied().filter(in_group).collect();
    let ids: HashSet<_> = selection.iter().collect();
    if members.is_empty() || !members.iter().all(|item| ids.contains(&item.id)) {
        return None;
    }
    let selected_unshown = unshown.iter().copied()
        .filter(in_group)
        .filter(|item| ids.contains(&item.id))
        .count();
    (members.len() + selected_unshown == selection.len()).then_some(members)
}

/// The item IDs affected by a committed editor command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// IDs that changed or were added.
    pub changed: Vec<String>,
    /// IDs that were deleted.
    pub deleted: Vec<String>,
}

/// An open board with undo history and transient preview items.
pub struct Board {
    editor: Editor,
    title: String,
    comment: String,
    committed: Vec<Node>,
    committed_index: HashMap<String, usize>,
    groups: BTreeMap<String, Group>,
    preview: BTreeMap<String, Node>,
    /// Locally created text draft being edited before first commit; survives `clear_preview` and `import_batch`.
    draft: Option<Node>,
    can_undo: bool,
    can_redo: bool,
    seed: u64,
    counter: u64,
    instance_id: u64,
    rev: u64,
    commit_rev: u64,
    preview_rev: u64,
    /// Group records changed since the last [`Board::take_groups_changed`] (a fill-only edit has no item change).
    groups_changed: bool,
}

fn index_by_id(items: &[Node]) -> HashMap<String, usize> {
    items.iter().enumerate().map(|(i, item)| (item.id.clone(), i)).collect()
}

impl Board {
    fn rebuild_index(&mut self) {
        self.committed_index.clear();
        self.committed_index.reserve(self.committed.len());
        for (i, item) in self.committed.iter().enumerate() {
            self.committed_index.insert(item.id.clone(), i);
        }
    }

    /// Open a board from an editor snapshot and initialize its ID generator.
    pub fn from_snapshot(bytes: &[u8], seed: u64) -> Result<Self> {
        let editor = Editor::from_snapshot(bytes)?;
        let view = editor.view()?;
        let committed_index = index_by_id(&view.items);
        Ok(Self {
            editor,
            title: view.title,
            comment: view.comment,
            committed: view.items,
            committed_index,
            groups: view.groups,
            preview: BTreeMap::new(),
            draft: None,
            can_undo: view.undo,
            can_redo: view.redo,
            seed,
            counter: 0,
            instance_id: NEXT_BOARD_ID.fetch_add(1, Ordering::Relaxed),
            rev: 0,
            commit_rev: 0,
            preview_rev: 0,
            groups_changed: false,
        })
    }

    /// Create a board containing one committed Put command with cleared history.
    pub fn from_items(title: &str, items: Vec<Node>, seed: u64) -> Result<Self> {
        let mut editor = Editor::new("board", title)?;
        if !items.is_empty() {
            editor.execute(Command::Put { items })?;
        }
        let snapshot = editor.snapshot()?;
        let editor = Editor::from_snapshot(&snapshot)?;
        let view = editor.view()?;
        let committed_index = index_by_id(&view.items);
        Ok(Self {
            editor,
            title: view.title,
            comment: view.comment,
            committed: view.items,
            committed_index,
            groups: view.groups,
            preview: BTreeMap::new(),
            draft: None,
            can_undo: view.undo,
            can_redo: view.redo,
            seed,
            counter: 0,
            instance_id: NEXT_BOARD_ID.fetch_add(1, Ordering::Relaxed),
            rev: 0,
            commit_rev: 0,
            preview_rev: 0,
            groups_changed: false,
        })
    }

    /// Monotonic `(board_instance, content_revision)` key bumped on item commits, imports and previews.
    pub fn revision(&self) -> (u64, u64) {
        (self.instance_id, self.rev)
    }

    /// Monotonic counter bumped only on local [`Board::commit`] calls (never on preview changes or imports).
    pub(crate) fn commit_rev(&self) -> u64 {
        self.commit_rev
    }

    /// Return the board title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Return the board-level comment thread (encoded like item comments).
    pub fn comment(&self) -> &str {
        &self.comment
    }

    /// Whether group records (name, parent or fill) changed since the last call; clears the flag.
    pub(crate) fn take_groups_changed(&mut self) -> bool {
        std::mem::take(&mut self.groups_changed)
    }

    /// Return the board's group hierarchy map (group ID -> name and optional parent).
    pub fn groups(&self) -> &BTreeMap<String, Group> {
        &self.groups
    }

    /// Return the outermost ancestor group ID for `group_id` (missing entry = top-level group).
    pub fn outermost_group<'a>(&'a self, group_id: &'a str) -> &'a str {
        outermost_group_id(&self.groups, group_id)
    }

    /// Return the outermost group ID of `item`, if it belongs to a group.
    pub fn item_outermost_group<'a>(&'a self, item: &'a Node) -> Option<&'a str> {
        item.group.as_deref().map(|g| self.outermost_group(g))
    }

    /// Return all item IDs in `items` sharing `item`'s outermost group, or just `[item.id]`.
    pub fn outermost_group_members(&self, items: &[&Node], item: &Node) -> Vec<String> {
        let Some(root) = self.item_outermost_group(item) else {
            return vec![item.id.clone()];
        };
        let mut out: Vec<String> = items
            .iter()
            .filter(|n| self.item_outermost_group(n) == Some(root))
            .map(|n| n.id.clone())
            .collect();
        if !out.contains(&item.id) {
            out.push(item.id.clone());
        }
        out
    }

    /// Return items in stable z then ID order, with previews replacing committed nodes
    /// and any transient preview-only or edit-session draft nodes appended.
    pub fn items(&self) -> Vec<&Node> {
        let mut out: Vec<&Node> = self
            .committed
            .iter()
            .map(|item| self.preview.get(&item.id).unwrap_or(item))
            .collect();
        for (id, node) in &self.preview {
            if !self.committed_index.contains_key(id) {
                out.push(node);
            }
        }
        if let Some(draft) = &self.draft
            && !self.committed_index.contains_key(&draft.id)
            && !self.preview.contains_key(&draft.id)
        {
            out.push(draft);
        }
        out
    }

    /// Return an item by ID, preferring its preview or edit-session draft value.
    pub fn get(&self, id: &str) -> Option<&Node> {
        self.preview
            .get(id)
            .or_else(|| self.draft.as_ref().filter(|d| d.id == id))
            .or_else(|| self.committed_index.get(id).and_then(|&i| self.committed.get(i)))
    }

    /// Look up an item ignoring transient previews and edit-session drafts.
    pub fn committed(&self, id: &str) -> Option<&Node> {
        self.committed_index.get(id).and_then(|&i| self.committed.get(i))
    }

    /// Maximum `z` value among committed items (ignoring transient previews), or `0.0` when empty.
    pub(crate) fn committed_max_z(&self) -> f64 {
        self.committed
            .iter()
            .map(|item| item.z)
            .max_by(f64::total_cmp)
            .unwrap_or(0.)
    }

    /// Return the stable item index for an ID, including transient preview-only and draft nodes.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        if let Some(&pos) = self.committed_index.get(id) {
            return Some(pos);
        }
        let mut extra = 0usize;
        for key in self.preview.keys() {
            if !self.committed_index.contains_key(key) {
                if key == id {
                    return Some(self.committed.len() + extra);
                }
                extra += 1;
            }
        }
        if let Some(draft) = &self.draft
            && !self.committed_index.contains_key(&draft.id)
            && !self.preview.contains_key(&draft.id)
            && draft.id == id
        {
            return Some(self.committed.len() + extra);
        }
        None
    }

    /// Return the active local edit-session text draft, if any.
    pub(crate) fn draft(&self) -> Option<&Node> {
        self.draft.as_ref()
    }

    /// Store or update the local edit-session text draft without touching history, previews, or sync.
    pub(crate) fn set_draft(&mut self, node: Node) {
        self.draft = Some(node);
        self.rev = self.rev.wrapping_add(1);
    }

    /// Remove and return the local edit-session text draft, if any.
    pub(crate) fn take_draft(&mut self) -> Option<Node> {
        let taken = self.draft.take();
        if taken.is_some() {
            self.rev = self.rev.wrapping_add(1);
        }
        taken
    }

    /// Generate a unique board-local item ID.
    pub fn new_id(&mut self) -> String {
        let id = format!("{:016x}-{}", self.seed, self.counter);
        self.counter = self.counter.wrapping_add(1);
        id
    }

    /// Replace the transient preview layer without touching editor history.
    pub fn preview(&mut self, nodes: Vec<Node>) {
        self.preview = nodes.into_iter().map(|item| (item.id.clone(), item)).collect();
        self.rev = self.rev.wrapping_add(1);
        self.preview_rev = self.preview_rev.wrapping_add(1);
    }

    /// Drop all transient previews.
    pub fn clear_preview(&mut self) {
        if !self.preview.is_empty() {
            self.preview.clear();
            self.rev = self.rev.wrapping_add(1);
            self.preview_rev = self.preview_rev.wrapping_add(1);
        }
    }

    /// Whether a live drag preview is changing any item.
    pub(crate) fn has_preview(&self) -> bool {
        !self.preview.is_empty()
    }

    /// Monotonic counter bumped whenever the transient preview overlay changes.
    pub(crate) fn preview_rev(&self) -> u64 {
        self.preview_rev
    }

    /// Whether the local user has an active preview for `id`.
    pub(crate) fn has_local_preview(&self, id: &str) -> bool {
        self.preview.contains_key(id)
    }

    /// Iterate all local transient preview nodes.
    pub(crate) fn preview_nodes(&self) -> impl Iterator<Item = &Node> {
        self.preview.values()
    }

    pub(crate) fn preview_ids(&self) -> Vec<String> {
        self.preview.keys().cloned().collect()
    }

    /// Execute a command, refresh committed items, and clear previews.
    pub fn commit(&mut self, command: Command) -> Result<Change> {
        let delta = self.editor.execute_delta(command)?;
        self.can_undo = delta.undo;
        self.can_redo = delta.redo;
        if !self.preview.is_empty() {
            self.preview.clear();
            self.preview_rev = self.preview_rev.wrapping_add(1);
        }
        self.rev = self.rev.wrapping_add(1);
        self.commit_rev = self.commit_rev.wrapping_add(1);
        if let Some(view) = delta.board {
            let old = std::mem::replace(&mut self.committed, view.items);
            self.rebuild_index();
            self.groups_changed |= self.groups != view.groups;
            self.groups = view.groups;
            self.title = view.title;
            self.comment = view.comment;
            let old_index = index_by_id(&old);
            let changed = self
                .committed
                .iter()
                .filter(|item| old_index.get(&item.id).and_then(|&i| old.get(i)) != Some(*item))
                .map(|item| item.id.clone())
                .collect();
            let deleted = old
                .iter()
                .filter(|item| !self.committed_index.contains_key(&item.id))
                .map(|item| item.id.clone())
                .collect();
            if self.draft.as_ref().is_some_and(|d| self.committed_index.contains_key(&d.id)) {
                self.draft = None;
            }
            return Ok(Change { changed, deleted });
        }
        self.title = delta.title;
        self.comment = delta.comment;
        for id in &delta.deleted_groups {
            self.groups_changed |= self.groups.remove(id).is_some();
        }
        for (id, group) in delta.groups {
            self.groups_changed |= self.groups.insert(id, group.clone()).as_ref() != Some(&group);
        }
        if !delta.deleted.is_empty() {
            self.committed.retain(|item| !delta.deleted.contains(&item.id));
            self.rebuild_index();
        }
        let mut changed = Vec::with_capacity(delta.items.len());
        for node in delta.items {
            changed.push(node.id.clone());
            if let Some(&idx) = self.committed_index.get(&node.id) {
                self.committed[idx] = node;
            } else {
                let idx = self.committed.len();
                self.committed_index.insert(node.id.clone(), idx);
                self.committed.push(node);
            }
        }
        self.committed.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
        self.rebuild_index();
        if self.draft.as_ref().is_some_and(|d| self.committed_index.contains_key(&d.id)) {
            self.draft = None;
        }
        Ok(Change { changed, deleted: delta.deleted })
    }

    /// Return whether an undo step is available.
    pub fn can_undo(&self) -> bool {
        self.can_undo
    }

    /// Return whether a redo step is available.
    pub fn can_redo(&self) -> bool {
        self.can_redo
    }

    /// Start merging the following commits into one undo step.
    pub fn begin_group(&mut self) -> Result<()> {
        self.editor.begin_undo_group().map_err(|error| anyhow!(error))
    }

    /// Stop merging commits into the open undo step.
    pub fn end_group(&mut self) {
        self.editor.end_undo_group();
    }

    /// Encode the committed document version for a sync hello.
    pub fn version(&self) -> Vec<u8> {
        self.editor.version()
    }

    /// Export updates missing from the given encoded version vector.
    pub fn updates_since(&self, version: &[u8]) -> Result<Vec<u8>> {
        self.editor.updates_since(version)
    }

    /// Import remote operations, clear previews and refresh the committed view and history flags.
    pub fn import(&mut self, bytes: &[u8]) -> Result<Change> {
        self.import_batch(std::slice::from_ref(&bytes.to_vec()))
    }

    /// Import several updates (or snapshots) with one view rebuild, e.g. a keeper catch-up.
    pub fn import_batch(&mut self, updates: &[Vec<u8>]) -> Result<Change> {
        let view = self.editor.import_updates_batch(updates)?;
        let next_index = index_by_id(&view.items);
        let changed = view.items.iter()
            .filter(|item| self.committed_index.get(&item.id).and_then(|&i| self.committed.get(i)) != Some(*item))
            .map(|item| item.id.clone()).collect();
        let deleted = self.committed.iter()
            .filter(|old| !next_index.contains_key(&old.id))
            .map(|item| item.id.clone()).collect();
        self.committed = view.items;
        self.committed_index = next_index;
        self.groups_changed |= self.groups != view.groups;
        self.groups = view.groups;
        self.title = view.title;
        self.comment = view.comment;
        self.can_undo = view.undo;
        self.can_redo = view.redo;
        if !self.preview.is_empty() {
            self.preview.clear();
            self.preview_rev = self.preview_rev.wrapping_add(1);
        }
        self.rev = self.rev.wrapping_add(1);
        Ok(Change { changed, deleted })
    }

    /// Export the board as an editor snapshot.
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        self.editor.snapshot().map_err(|error| anyhow!(error))
    }

    /// Return attached import source records from the board document.
    pub fn sources(&self) -> Result<Vec<ref_editor::Source>> {
        self.editor.sources().map_err(|error| anyhow!(error))
    }

    /// Return every asset hash referenced by the live undo/redo history window or transient previews.
    pub fn history_assets(&self) -> std::collections::BTreeSet<String> {
        let mut out = self.editor.history_assets();
        for node in self.preview.values() {
            if let Some(asset) = &node.asset {
                out.insert(asset.clone());
            }
        }
        out
    }
}

/// The version a Loro update or snapshot ends at, read from its header without importing it.
/// For an update it holds only the peers inside the update (merge it into a known version).
pub fn end_version(bytes: &[u8]) -> Result<Vec<u8>> {
    let meta = loro::LoroDoc::decode_import_blob_meta(bytes, false).map_err(|e| anyhow!("{e}"))?;
    Ok(meta.partial_end_vv.encode())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_editor::{Kind, Node};
    use std::collections::BTreeSet;

    fn item(id: &str, x: f64, y: f64) -> Node {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "note", "x": x, "y": y, "width": 100, "height": 60,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "",
            "fill": "#ffffff", "stroke": "#000000", "strokeWidth": 0, "text": "note",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap_or_else(|_| panic!("invalid test item: {id}"))
    }

    #[test]
    fn undo_restores_deleted_item() {
        let original = item("a", 12., 34.);
        let mut board = Board::from_items("Board", vec![original.clone(), item("b", 1., 2.)], 1).unwrap();
        board.commit(Command::Delete { ids: vec!["a".into()] }).unwrap();
        board.commit(Command::Undo).unwrap();
        let restored = board.get("a").unwrap();
        assert_eq!(restored.id, original.id);
        assert_eq!((restored.x, restored.y), (original.x, original.y));
        assert!(matches!(restored.kind, Kind::Note));
    }

    #[test]
    fn preview_is_not_history() {
        let original = item("a", 12., 34.);
        let mut board = Board::from_items("Board", vec![original], 1).unwrap();
        let mut moved = board.get("a").unwrap().clone();
        moved.x = 99.;
        board.preview(vec![moved]);
        assert_eq!(board.get("a").unwrap().x, 99.);
        assert!(!board.can_undo());
        board.clear_preview();
        assert_eq!(board.get("a").unwrap().x, 12.);
    }

    #[test]
    fn new_ids_are_unique() {
        let mut a = Board::from_items("A", vec![], 1).unwrap();
        let mut b = Board::from_items("B", vec![], 2).unwrap();
        let ids: BTreeSet<_> = (0..1000).map(|_| a.new_id()).collect();
        assert_eq!(ids.len(), 1000);
        assert!(ids.is_disjoint(&[b.new_id()].into_iter().collect()));
    }

    #[test]
    fn end_version_reads_snapshot_and_update_without_import() {
        let mut board = Board::from_items("A", vec![], 1).unwrap();
        let before = board.version();
        board.commit(Command::Rename { title: "B".into() }).unwrap();
        let snapshot = board.snapshot().unwrap();
        assert!(crate::sync::same_version(&end_version(&snapshot).unwrap(), &board.version()));
        let update = board.updates_since(&before).unwrap();
        let mut known = loro::VersionVector::decode(&before).unwrap();
        known.merge(&loro::VersionVector::decode(&end_version(&update).unwrap()).unwrap());
        assert!(crate::sync::same_version(&known.encode(), &board.version()));
        assert!(end_version(b"not loro").is_err());
    }

    #[test]
    fn outermost_group_id_handles_nesting_and_cycles() {
        let mut groups = BTreeMap::new();
        groups.insert("root".into(), Group { name: "Root".into(), parent: None, fill: None });
        groups.insert("mid".into(), Group { name: "Mid".into(), parent: Some("root".into()), fill: None });
        groups.insert("leaf".into(), Group { name: "Leaf".into(), parent: Some("mid".into()), fill: None });
        groups.insert("self".into(), Group { name: "Self".into(), parent: Some("self".into()), fill: None });
        groups.insert("c1".into(), Group { name: "C1".into(), parent: Some("c2".into()), fill: None });
        groups.insert("c2".into(), Group { name: "C2".into(), parent: Some("c1".into()), fill: None });
        groups.insert("t1".into(), Group { name: "T1".into(), parent: Some("t2".into()), fill: None });
        groups.insert("t2".into(), Group { name: "T2".into(), parent: Some("t3".into()), fill: None });
        groups.insert("t3".into(), Group { name: "T3".into(), parent: Some("t1".into()), fill: None });

        assert_eq!(outermost_group_id(&groups, "missing"), "missing");
        assert_eq!(outermost_group_id(&groups, "root"), "root");
        assert_eq!(outermost_group_id(&groups, "mid"), "root");
        assert_eq!(outermost_group_id(&groups, "leaf"), "root");
        assert_eq!(outermost_group_id(&groups, "self"), "self");
        assert_eq!(outermost_group_id(&groups, "c1"), "c1");
        assert_eq!(outermost_group_id(&groups, "c2"), "c1");
        assert_eq!(outermost_group_id(&groups, "t1"), "t1");
        assert_eq!(outermost_group_id(&groups, "t3"), "t1");
    }

    #[test]
    fn board_index_stays_consistent_across_edits() {
        let mut board = Board::from_items("A", vec![item("a", 0., 0.), item("b", 10., 0.)], 1).unwrap();
        assert_eq!(board.index_of("a"), Some(0));
        assert_eq!(board.index_of("b"), Some(1));

        // Re-order via z-change, add a new item, delete one, and undo.
        let mut a = board.get("a").unwrap().clone();
        a.z = 5.;
        let mut c = item("c", 20., 0.);
        c.z = 2.;
        board.commit(Command::Put { items: vec![a, c] }).unwrap();
        assert_eq!(board.index_of("b"), Some(0));
        assert_eq!(board.index_of("c"), Some(1));
        assert_eq!(board.index_of("a"), Some(2));
        assert_eq!(board.get("a").unwrap().z, 5.);

        board.commit(Command::Delete { ids: vec!["c".into()] }).unwrap();
        assert_eq!(board.get("c"), None);
        assert_eq!(board.index_of("c"), None);
        assert_eq!(board.index_of("a"), Some(1));

        board.commit(Command::Undo).unwrap();
        assert_eq!(board.index_of("c"), Some(1));
        assert_eq!(board.index_of("a"), Some(2));
    }
}

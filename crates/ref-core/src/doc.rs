//! Board document state with committed items and a non-history preview layer.
use anyhow::{anyhow, Result};
use ref_editor::{Command, Editor, Group, Node};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BOARD_ID: AtomicU64 = AtomicU64::new(1);

/// Resolve the outermost ancestor group ID for `group_id` (missing entry = top-level group).
pub(crate) fn outermost_group_id<'a>(groups: &'a BTreeMap<String, Group>, group_id: &'a str) -> &'a str {
    let mut cur = group_id;
    let mut seen = HashSet::from([cur]);
    while let Some(parent) = groups.get(cur).and_then(|g| g.parent.as_deref()) {
        if !seen.insert(parent) {
            break;
        }
        cur = parent;
    }
    cur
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
    groups: BTreeMap<String, Group>,
    preview: BTreeMap<String, Node>,
    can_undo: bool,
    can_redo: bool,
    seed: u64,
    counter: u64,
    instance_id: u64,
    rev: u64,
}

impl Board {
    /// Open a board from an editor snapshot and initialize its ID generator.
    pub fn from_snapshot(bytes: &[u8], seed: u64) -> Result<Self> {
        let editor = Editor::from_snapshot(bytes)?;
        let view = editor.view()?;
        Ok(Self {
            editor,
            title: view.title,
            comment: view.comment,
            committed: view.items,
            groups: view.groups,
            preview: BTreeMap::new(),
            can_undo: view.undo,
            can_redo: view.redo,
            seed,
            counter: 0,
            instance_id: NEXT_BOARD_ID.fetch_add(1, Ordering::Relaxed),
            rev: 0,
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
        Ok(Self {
            editor,
            title: view.title,
            comment: view.comment,
            committed: view.items,
            groups: view.groups,
            preview: BTreeMap::new(),
            can_undo: view.undo,
            can_redo: view.redo,
            seed,
            counter: 0,
            instance_id: NEXT_BOARD_ID.fetch_add(1, Ordering::Relaxed),
            rev: 0,
        })
    }

    /// Monotonic `(board_instance, content_revision)` key bumped on item commits, imports and previews.
    pub fn revision(&self) -> (u64, u64) {
        (self.instance_id, self.rev)
    }

    /// Return the board title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Return the board-level comment thread (encoded like item comments).
    pub fn comment(&self) -> &str {
        &self.comment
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
    /// and any transient preview-only nodes (e.g. live draw/connector strokes) appended.
    pub fn items(&self) -> Vec<&Node> {
        let mut out: Vec<&Node> = self
            .committed
            .iter()
            .map(|item| self.preview.get(&item.id).unwrap_or(item))
            .collect();
        for (id, node) in &self.preview {
            if !self.committed.iter().any(|c| &c.id == id) {
                out.push(node);
            }
        }
        out
    }

    /// Return an item by ID, preferring its preview value.
    pub fn get(&self, id: &str) -> Option<&Node> {
        self.preview
            .get(id)
            .or_else(|| self.committed.iter().find(|item| item.id == id))
    }

    /// Look up an item ignoring transient previews.
    pub fn committed(&self, id: &str) -> Option<&Node> {
        self.committed.iter().find(|item| item.id == id)
    }

    /// Maximum `z` value among committed items (ignoring transient previews), or `0.0` when empty.
    pub(crate) fn committed_max_z(&self) -> f64 {
        self.committed
            .iter()
            .map(|item| item.z)
            .max_by(f64::total_cmp)
            .unwrap_or(0.)
    }

    /// Return the stable item index for an ID, including transient preview-only nodes.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        if let Some(pos) = self.committed.iter().position(|item| item.id == id) {
            return Some(pos);
        }
        let mut extra = 0usize;
        for key in self.preview.keys() {
            if !self.committed.iter().any(|c| &c.id == key) {
                if key == id {
                    return Some(self.committed.len() + extra);
                }
                extra += 1;
            }
        }
        None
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
    }

    /// Drop all transient previews.
    pub fn clear_preview(&mut self) {
        if !self.preview.is_empty() {
            self.preview.clear();
            self.rev = self.rev.wrapping_add(1);
        }
    }

    /// Whether a live drag preview is changing any item.
    pub(crate) fn has_preview(&self) -> bool {
        !self.preview.is_empty()
    }

    pub(crate) fn preview_ids(&self) -> Vec<String> {
        self.preview.keys().cloned().collect()
    }

    /// Execute a command, refresh committed items, and clear previews.
    pub fn commit(&mut self, command: Command) -> Result<Change> {
        let delta = self.editor.execute_delta(command)?;
        self.can_undo = delta.undo;
        self.can_redo = delta.redo;
        self.preview.clear();
        self.rev = self.rev.wrapping_add(1);
        if let Some(view) = delta.board {
            let old = std::mem::replace(&mut self.committed, view.items);
            self.groups = view.groups;
            self.title = view.title;
            self.comment = view.comment;
            let changed = self
                .committed
                .iter()
                .filter(|item| old.iter().find(|prev| prev.id == item.id) != Some(*item))
                .map(|item| item.id.clone())
                .collect();
            let deleted = old
                .iter()
                .filter(|item| !self.committed.iter().any(|cur| cur.id == item.id))
                .map(|item| item.id.clone())
                .collect();
            return Ok(Change { changed, deleted });
        }
        self.title = delta.title;
        self.comment = delta.comment;
        for id in &delta.deleted_groups {
            self.groups.remove(id);
        }
        for (id, group) in delta.groups {
            self.groups.insert(id, group);
        }
        if !delta.deleted.is_empty() {
            self.committed.retain(|item| !delta.deleted.contains(&item.id));
        }
        let mut changed = Vec::with_capacity(delta.items.len());
        for node in delta.items {
            changed.push(node.id.clone());
            if let Some(slot) = self.committed.iter_mut().find(|item| item.id == node.id) {
                *slot = node;
            } else {
                self.committed.push(node);
            }
        }
        self.committed.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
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
        let changed = view.items.iter()
            .filter(|item| self.committed.iter().find(|old| old.id == item.id) != Some(*item))
            .map(|item| item.id.clone()).collect();
        let deleted = self.committed.iter()
            .filter(|old| !view.items.iter().any(|item| item.id == old.id))
            .map(|item| item.id.clone()).collect();
        self.committed = view.items;
        self.groups = view.groups;
        self.title = view.title;
        self.comment = view.comment;
        self.can_undo = view.undo;
        self.can_redo = view.redo;
        self.preview.clear();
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
}

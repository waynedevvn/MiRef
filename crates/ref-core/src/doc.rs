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

/// The group IDs from `group_id` up to its outermost ancestor (cycle-safe).
pub(crate) fn group_chain<'a>(groups: &'a BTreeMap<String, Group>, group_id: &'a str) -> Vec<&'a str> {
    let mut chain = vec![group_id];
    let mut at = group_id;
    while let Some(parent) = groups.get(at).and_then(|g| g.parent.as_deref()) {
        if chain.contains(&parent) || chain.len() > 64 {
            break;
        }
        chain.push(parent);
        at = parent;
    }
    chain
}

/// Whether `item_group` is `gid` itself or one of its descendants in the group hierarchy (cycle-safe).
pub(crate) fn in_group_subtree(groups: &BTreeMap<String, Group>, item_group: &str, gid: &str) -> bool {
    let mut cur = item_group;
    let mut steps = 0;
    while cur != gid {
        let Some(parent) = groups.get(cur).and_then(|g| g.parent.as_deref()) else {
            return false;
        };
        if parent == cur || steps > 64 {
            return false;
        }
        steps += 1;
        cur = parent;
    }
    true
}

/// The groups to try, deepest first, for a selection whose first member's group heads `chain` (cycle-safe).
///
/// A CRDT merge can make two groups each other's parent. Every group in that cycle then holds the
/// others' items, so the first chain entry would win by selection order: the cycle itself resolves at
/// its lowest ID, which matches `group_fill::layout_parents`. A group hanging below the cycle is not
/// part of it, so the tail `chain[..closes]` is walked first: a child group under an ancestor cycle
/// still resolves to itself.
fn group_walk<'a>(groups: &BTreeMap<String, Group>, chain: &[&'a str]) -> Vec<&'a str> {
    let Some(&last) = chain.last() else { return Vec::new() };
    let closes = groups
        .get(last)
        .and_then(|g| g.parent.as_deref())
        .and_then(|parent| chain.iter().position(|id| *id == parent));
    match closes {
        Some(at) => {
            let mut walk = chain[..at].to_vec();
            walk.extend(chain[at..].iter().copied().min());
            walk
        }
        None => chain.to_vec(),
    }
}

/// Resolve a selection of one group, with all visible members selected, as `(group_id, visible_members)`.
///
/// The deepest matching group wins, so selecting a nested child group's members resolves to the child
/// (not the outermost group that contains it); a selection of the whole outer group still resolves to it.
///
/// Requires `selection.len() >= 2` so a single-item selection (including drilling into a member or
/// a 2-member group with one hidden member, consistent with `Move`) transforms as an individual item.
pub(crate) fn selected_group<'a>(
    groups: &'a BTreeMap<String, Group>,
    visible: &[&'a Node],
    unshown: &[&'a Node],
    selection: &[String],
) -> Option<(&'a str, Vec<&'a Node>)> {
    if selection.len() < 2 {
        return None;
    }
    let first = visible.iter().chain(unshown).find(|item| item.id == selection[0])?;
    let ids: HashSet<&str> = selection.iter().map(String::as_str).collect();
    // Ascend from the first selected item: the first group whose members are exactly the selection is
    // the deepest match, so a child group is preferred over the outermost group that contains it.
    let chain = group_chain(groups, first.group.as_deref()?);
    for gid in group_walk(groups, &chain) {
        let in_group = |item: &&Node| {
            item.group.as_deref().is_some_and(|id| in_group_subtree(groups, id, gid))
        };
        let members: Vec<&'a Node> = visible.iter().copied().filter(in_group).collect();
        if members.is_empty() || !members.iter().all(|item| ids.contains(item.id.as_str())) {
            continue;
        }
        let selected_unshown = unshown.iter().copied().filter(in_group)
            .filter(|item| ids.contains(item.id.as_str()))
            .count();
        if members.len() + selected_unshown == selection.len() {
            return Some((gid, members));
        }
    }
    None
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
    small: BTreeMap<String, String>,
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
    /// Whether an outer undo group was started via [`Board::begin_group`].
    in_undo_group: bool,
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
        Self::from_editor(Editor::from_snapshot(bytes)?, seed)
    }

    pub(crate) fn from_editor(editor: Editor, seed: u64) -> Result<Self> {
        let view = editor.view()?;
        let committed_index = index_by_id(&view.items);
        Ok(Self {
            small: editor.small(),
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
            in_undo_group: false,
        })
    }

    /// Create a board containing one committed Put command with cleared history.
    pub fn from_items(title: &str, items: Vec<Node>, seed: u64) -> Result<Self> {
        Self::from_bundle(title, items, BTreeMap::new(), seed)
    }

    /// Create a board from items and the group records they belong to.
    pub fn from_bundle(title: &str, items: Vec<Node>, groups: BTreeMap<String, Group>, seed: u64) -> Result<Self> {
        let mut editor = Editor::new("board", title)?;
        if !items.is_empty() || !groups.is_empty() {
            editor.execute(if groups.is_empty() { Command::Put { items } } else { Command::PutBundle { groups, items } })?;
        }
        let snapshot = editor.snapshot()?;
        let editor = Editor::from_snapshot(&snapshot)?;
        let view = editor.view()?;
        let committed_index = index_by_id(&view.items);
        Ok(Self {
            small: editor.small(),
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
            in_undo_group: false,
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

    /// Replace the transient preview layer without touching editor history, propagating parent
    /// transform deltas to unselected descendants.
    pub fn preview(&mut self, mut nodes: Vec<Node>) {
        if !nodes.is_empty() {
            let committed_refs: Vec<&Node> = self.committed.iter().collect();
            append_descendant_transforms_with(
                &committed_refs,
                |id| self.committed_index.get(id).and_then(|&i| self.committed.get(i)),
                &mut nodes,
            );
        }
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

    /// Execute a command, propagating parent transforms, promoting orphaned children, and
    /// pruning groups that became empty in the same undo step, then refresh committed state.
    pub fn commit(&mut self, mut command: Command) -> Result<Change> {
        if let Command::Put { items } = &mut command {
            let committed_refs: Vec<&Node> = self.committed.iter().collect();
            append_descendant_transforms_with(
                &committed_refs,
                |id| self.committed_index.get(id).and_then(|&i| self.committed.get(i)),
                items,
            );
        }

        let promoted = self.promoted_children_for(&command);
        let empty_groups = self.newly_emptied_groups_for(&command, &promoted);

        let mut steps = Vec::with_capacity(3);
        if !promoted.is_empty() {
            steps.push(Command::Put { items: promoted });
        }
        steps.push(command);
        if !empty_groups.is_empty() {
            steps.push(Command::DeleteGroups { ids: empty_groups });
        }

        let need_group = steps.len() > 1 && !self.in_undo_group;
        if need_group {
            self.editor.begin_undo_group().map_err(|error| anyhow!(error))?;
        }
        let mut merged_changed: Vec<String> = Vec::new();
        let mut merged_deleted: Vec<String> = Vec::new();
        for step in steps {
            match self.apply_one_command(step) {
                Ok(change) => {
                    for id in change.changed {
                        if !merged_changed.contains(&id) {
                            merged_changed.push(id);
                        }
                    }
                    for id in change.deleted {
                        if !merged_deleted.contains(&id) {
                            merged_deleted.push(id);
                        }
                    }
                }
                Err(error) => {
                    if need_group {
                        self.editor.end_undo_group();
                    }
                    return Err(error);
                }
            }
        }
        if need_group {
            self.editor.end_undo_group();
        }
        merged_changed.retain(|id| !merged_deleted.contains(id));
        Ok(Change { changed: merged_changed, deleted: merged_deleted })
    }

    fn apply_one_command(&mut self, command: Command) -> Result<Change> {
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

    /// Children whose parent is being deleted get promoted to their nearest surviving ancestor.
    fn promoted_children_for(&self, command: &Command) -> Vec<Node> {
        let Command::Delete { ids } = command else { return Vec::new() };
        if ids.is_empty() {
            return Vec::new();
        }
        let deleted: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for item in &self.committed {
            if deleted.contains(item.id.as_str()) {
                continue;
            }
            let Some(direct_parent) = item.parent_id.as_deref() else { continue };
            if !deleted.contains(direct_parent) {
                continue;
            }
            let mut cur = self.committed(direct_parent).and_then(|p| p.parent_id.as_deref());
            let mut seen = HashSet::from([item.id.as_str(), direct_parent]);
            while let Some(pid) = cur {
                if !deleted.contains(pid) {
                    break;
                }
                if !seen.insert(pid) {
                    cur = None;
                    break;
                }
                cur = self.committed(pid).and_then(|p| p.parent_id.as_deref());
            }
            let mut next = item.clone();
            next.parent_id = cur.map(str::to_owned);
            out.push(next);
        }
        out
    }

    /// Groups that had at least one item or child group before `command`, and zero after.
    fn newly_emptied_groups_for(&self, command: &Command, promoted: &[Node]) -> Vec<String> {
        match command {
            Command::Delete { .. }
            | Command::Put { .. }
            | Command::PutBundle { .. }
            | Command::PutGroups { .. }
            | Command::DeleteGroups { .. } => {}
            _ => return Vec::new(),
        }
        let mut had_member: HashSet<&str> = HashSet::new();
        for item in &self.committed {
            if let Some(g) = item.group.as_deref() {
                had_member.insert(g);
            }
        }
        for group in self.groups.values() {
            if let Some(p) = group.parent.as_deref() {
                had_member.insert(p);
            }
        }
        if had_member.is_empty() {
            return Vec::new();
        }
        let mut sim_groups: BTreeMap<&str, Option<&str>> = self
            .groups
            .iter()
            .map(|(id, g)| (id.as_str(), g.parent.as_deref()))
            .collect();
        let mut sim_item_groups: HashMap<&str, Option<&str>> = self
            .committed
            .iter()
            .map(|item| (item.id.as_str(), item.group.as_deref()))
            .collect();
        for item in promoted {
            sim_item_groups.insert(item.id.as_str(), item.group.as_deref());
        }
        match command {
            Command::Delete { ids } => {
                for id in ids {
                    sim_item_groups.remove(id.as_str());
                }
            }
            Command::Put { items } => {
                for item in items {
                    sim_item_groups.insert(item.id.as_str(), item.group.as_deref());
                }
            }
            Command::PutBundle { items, groups } => {
                for item in items {
                    sim_item_groups.insert(item.id.as_str(), item.group.as_deref());
                }
                for (id, g) in groups {
                    sim_groups.insert(id.as_str(), g.parent.as_deref());
                }
            }
            Command::PutGroups { groups } => {
                for (id, g) in groups {
                    sim_groups.insert(id.as_str(), g.parent.as_deref());
                }
            }
            Command::DeleteGroups { ids } => {
                for id in ids {
                    sim_groups.remove(id.as_str());
                }
            }
            _ => {}
        }
        let item_groups: HashSet<&str> = sim_item_groups.values().flatten().copied().collect();
        let mut removed: Vec<String> = Vec::new();
        loop {
            let child_parents: HashSet<&str> = sim_groups.values().flatten().copied().collect();
            let newly_empty: Vec<&str> = sim_groups
                .keys()
                .copied()
                .filter(|gid| {
                    had_member.contains(gid) && !item_groups.contains(gid) && !child_parents.contains(gid)
                })
                .collect();
            if newly_empty.is_empty() {
                break;
            }
            for gid in newly_empty {
                sim_groups.remove(gid);
                removed.push(gid.to_owned());
            }
        }
        removed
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
        self.editor.begin_undo_group().map_err(|error| anyhow!(error))?;
        self.in_undo_group = true;
        Ok(())
    }

    /// Stop merging commits into the open undo step.
    pub fn end_group(&mut self) {
        self.in_undo_group = false;
        self.editor.end_undo_group();
    }

    /// Configure the maximum number of undo steps retained by this board (`10..=2000`).
    pub fn set_undo_limit(&mut self, max_steps: usize) {
        self.editor.set_undo_limit(max_steps);
    }

    /// Encode the committed document version for a sync hello.
    pub fn version(&self) -> Vec<u8> {
        self.editor.version()
    }

    /// Return the board id stored inside the underlying editor document.
    pub fn id(&self) -> Result<String> {
        self.editor.doc_id().map_err(|error| anyhow!(error))
    }

    /// Return the committed oplog version vector.
    pub fn oplog_vv(&self) -> loro::VersionVector {
        self.editor.oplog_vv()
    }

    /// Install a pre-commit signing hook on the underlying Loro document.
    pub fn set_commit_hook(
        &mut self,
        hook: impl Fn(&loro::LoroDoc, &loro::PreCommitCallbackPayload) -> Option<String> + Send + Sync + 'static,
    ) {
        self.editor.set_commit_hook(hook);
    }

    /// Remove any active pre-commit hook on the underlying Loro document.
    pub fn clear_commit_hook(&mut self) {
        self.editor.clear_commit_hook();
    }

    /// Append a no-op endorsing commit referencing all current DAG frontiers without touching undo history.
    pub fn endorse(&mut self, tag: &str) -> Result<()> {
        self.editor.endorse(tag).map_err(|error| anyhow!(error))
    }

    /// Small copies of the board's pictures by the hash of their original, as the document holds them.
    pub fn small(&self) -> &BTreeMap<String, String> {
        &self.small
    }

    /// Hash of the small copy of `asset`, if it has one.
    pub fn small_file(&self, asset: &str) -> Option<&str> {
        ref_editor::SmallPicture::parse(self.small.get(asset)?).file
    }

    /// Record small copies; not a step of undo.
    pub fn set_small(&mut self, entries: &[(String, String)]) -> Result<()> {
        self.editor.set_small(entries).map_err(|error| anyhow!(error))?;
        self.small.extend(entries.iter().cloned());
        Ok(())
    }

    /// Export updates missing from the given encoded version vector.
    pub fn updates_since(&self, version: &[u8]) -> Result<Vec<u8>> {
        self.editor.updates_since(version)
    }

    /// Import remote operations, clear previews and refresh the committed view and history flags.
    pub fn import(&mut self, bytes: &[u8]) -> Result<Change> {
        self.import_batch(std::slice::from_ref(&bytes.to_vec()))
    }

    /// Import remote operations after running `verify` on the forked `probe` document.
    pub fn import_verified(
        &mut self,
        bytes: &[u8],
        verify: impl FnOnce(&loro::LoroDoc, &loro::VersionVector, &loro::VersionVector) -> Result<()>,
    ) -> Result<Change> {
        self.import_batch_verified(std::slice::from_ref(&bytes.to_vec()), verify)
    }

    /// Import several updates (or snapshots) with one view rebuild, e.g. a keeper catch-up.
    pub fn import_batch(&mut self, updates: &[Vec<u8>]) -> Result<Change> {
        self.import_batch_verified(updates, |_, _, _| Ok(()))
    }

    /// Import several updates (or snapshots) after running `verify` on the forked `probe` document.
    pub fn import_batch_verified(
        &mut self,
        updates: &[Vec<u8>],
        verify: impl FnOnce(&loro::LoroDoc, &loro::VersionVector, &loro::VersionVector) -> Result<()>,
    ) -> Result<Change> {
        let view = self.editor.import_updates_batch_verified(updates, verify)?;
        let next_index = index_by_id(&view.items);
        let small = self.editor.small();
        let looks_new = |item: &Node| item.asset.as_ref().is_some_and(|asset| small.get(asset) != self.small.get(asset));
        let changed = view.items.iter()
            .filter(|item| self.committed_index.get(&item.id).and_then(|&i| self.committed.get(i)) != Some(*item) || looks_new(item))
            .map(|item| item.id.clone()).collect();
        let deleted = self.committed.iter()
            .filter(|old| !next_index.contains_key(&old.id))
            .map(|item| item.id.clone()).collect();
        self.small = small;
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

    /// The hashes whose bytes an undo/redo step or transient preview may still need locally: the
    /// embedded users' originals plus every preview. A hash only linked items use is not in it.
    pub fn history_blobs(&self) -> std::collections::BTreeSet<String> {
        let mut out = self.editor.history_embedded_assets();
        out.extend(self.editor.history_links().into_iter().map(|link| link.preview));
        for node in self.preview.values() {
            if let Some(asset) = &node.asset {
                out.insert(asset.clone());
            }
            if let Some(link) = &node.linked_image {
                out.insert(link.preview.clone());
            }
        }
        out
    }

    /// Link bindings reachable from the undo/redo window.
    pub fn history_bindings(&self) -> std::collections::BTreeSet<String> {
        self.editor.history_links().into_iter().map(|link| link.binding).collect()
    }

    pub(crate) fn history_link_items(&self) -> Result<Vec<(String, ref_editor::LinkedImage)>> {
        self.editor.history_link_items()
    }
}

/// Whether `candidate` is `ancestor` or a descendant of `ancestor` via `parent_id`.
pub(crate) fn is_item_descendant(board: &Board, candidate: &str, ancestor: &str) -> bool {
    let mut cur = Some(candidate);
    let mut seen = HashSet::new();
    while let Some(id) = cur {
        if id == ancestor {
            return true;
        }
        if !seen.insert(id) {
            break;
        }
        cur = board.get(id).and_then(|n| n.parent_id.as_deref());
    }
    false
}

/// Append transformed descendants for any parent in `updated` whose geometry changed, skipping
/// descendants already present in `updated` (so selecting both parent and child never double-applies).
pub(crate) fn append_descendant_transforms(board: &Board, updated: &mut Vec<Node>) {
    let items = board.items();
    append_descendant_transforms_with(&items, |id| board.get(id), updated);
}

fn append_descendant_transforms_with<'a>(
    items: &[&'a Node],
    lookup_old: impl Fn(&str) -> Option<&'a Node>,
    updated: &mut Vec<Node>,
) {
    if updated.is_empty() {
        return;
    }
    let mut already: HashSet<String> = updated.iter().map(|n| n.id.clone()).collect();
    let mut children_of: HashMap<&str, Vec<&Node>> = HashMap::new();
    for item in items {
        if let Some(pid) = item.parent_id.as_deref() {
            children_of.entry(pid).or_default().push(*item);
        }
    }
    let direct_count = updated.len();
    append_frame_contents(items, &lookup_old, updated, &mut already);
    if children_of.is_empty() {
        return;
    }
    for idx in 0..direct_count {
        let new_p = updated[idx].clone();
        let Some(old_p) = lookup_old(&new_p.id) else { continue };
        if old_p.kind == ref_editor::Kind::Connector
            || old_p.crop != new_p.crop
            || old_p.text != new_p.text
            || !geometry_changed(old_p, &new_p)
        {
            continue;
        }
        let mut queue: Vec<&str> = vec![new_p.id.as_str()];
        let mut visited: HashSet<&str> = HashSet::from([new_p.id.as_str()]);
        while let Some(pid) = queue.pop() {
            let Some(kids) = children_of.get(pid) else { continue };
            for kid in kids {
                if !visited.insert(kid.id.as_str()) {
                    continue;
                }
                if already.contains(&kid.id) {
                    continue;
                }
                if kid.kind == ref_editor::Kind::Connector
                    && (kid.start_binding.is_some() || kid.end_binding.is_some())
                {
                    queue.push(kid.id.as_str());
                    continue;
                }
                already.insert(kid.id.clone());
                updated.push(transform_descendant(kid, old_p, &new_p));
                queue.push(kid.id.as_str());
            }
        }
    }
}

/// A frame that only moved (same size, rotation and flips) carries every unlocked item fully inside
/// its old box along, nested frames included. Containment stays geometric: no parent field.
fn append_frame_contents<'a>(
    items: &[&'a Node],
    lookup_old: &impl Fn(&str) -> Option<&'a Node>,
    updated: &mut Vec<Node>,
    already: &mut HashSet<String>,
) {
    let mut moved: Vec<(Node, [f64; 2])> = Vec::new();
    for new_p in updated.iter() {
        let Some(old_p) = lookup_old(&new_p.id) else { continue };
        if let Some(d) = frame_translation(old_p, new_p) {
            moved.push((old_p.clone(), d));
        }
    }
    while let Some((frame, d)) = moved.pop() {
        for kid in items {
            if kid.locked
                || already.contains(&kid.id)
                || !frame_contains(&frame, kid)
                || (kid.kind == ref_editor::Kind::Connector
                    && (kid.start_binding.is_some() || kid.end_binding.is_some()))
            {
                continue;
            }
            already.insert(kid.id.clone());
            let mut next = (*kid).clone();
            next.x += d[0];
            next.y += d[1];
            if kid.kind == ref_editor::Kind::Frame {
                moved.push(((*kid).clone(), d));
            }
            updated.push(next);
        }
    }
}

fn frame_translation(old_p: &Node, new_p: &Node) -> Option<[f64; 2]> {
    if old_p.kind != ref_editor::Kind::Frame
        || (old_p.width - new_p.width).abs() > 1e-9
        || (old_p.height - new_p.height).abs() > 1e-9
        || (old_p.rotation - new_p.rotation).abs() > 1e-9
        || old_p.flip_x != new_p.flip_x
        || old_p.flip_y != new_p.flip_y
    {
        return None;
    }
    let d = [new_p.x - old_p.x, new_p.y - old_p.y];
    (d[0].abs() > 1e-9 || d[1].abs() > 1e-9).then_some(d)
}

/// Whether `node`'s box lies fully inside `frame`'s box.
pub(crate) fn frame_contains(frame: &Node, node: &Node) -> bool {
    let f = crate::arrange::bounds(frame);
    let b = crate::arrange::bounds(node);
    frame.id != node.id
        && node.parent_id.is_none()
        && b[0] >= f[0] && b[1] >= f[1]
        && b[0] + b[2] <= f[0] + f[2] && b[1] + b[3] <= f[1] + f[3]
}

fn geometry_changed(a: &Node, b: &Node) -> bool {
    (a.x - b.x).abs() > 1e-9
        || (a.y - b.y).abs() > 1e-9
        || (a.width - b.width).abs() > 1e-9
        || (a.height - b.height).abs() > 1e-9
        || (a.rotation - b.rotation).abs() > 1e-9
        || a.flip_x != b.flip_x
        || a.flip_y != b.flip_y
}

fn transform_descendant(child: &Node, old_p: &Node, new_p: &Node) -> Node {
    let oc = [old_p.x + old_p.width / 2.0, old_p.y + old_p.height / 2.0];
    let nc = [new_p.x + new_p.width / 2.0, new_p.y + new_p.height / 2.0];
    let mut next = child.clone();
    let mut eff_rot = old_p.rotation;
    if old_p.flip_x != new_p.flip_x {
        next = crate::transform::flip_about(&next, oc, true);
        eff_rot = crate::transform::normalize_rotation(-eff_rot);
    }
    if old_p.flip_y != new_p.flip_y {
        next = crate::transform::flip_about(&next, oc, false);
        eff_rot = crate::transform::normalize_rotation(-eff_rot);
    }
    let d_rot = crate::transform::normalize_rotation(new_p.rotation - eff_rot);
    if d_rot.abs() > 1e-9 {
        next = crate::transform::rotate_about(&next, oc, d_rot);
        next.rotation = crate::transform::normalize_rotation(next.rotation);
    }
    let sx = if old_p.width > 1e-9 { new_p.width / old_p.width } else { 1.0 };
    let sy = if old_p.height > 1e-9 { new_p.height / old_p.height } else { 1.0 };
    if (sx - 1.0).abs() > 1e-9 || (sy - 1.0).abs() > 1e-9 {
        let cc = [next.x + next.width / 2.0, next.y + next.height / 2.0];
        let (dx, dy) = (cc[0] - oc[0], cc[1] - oc[1]);
        let (sin, cos) = new_p.rotation.to_radians().sin_cos();
        let lx = dx * cos + dy * sin;
        let ly = -dx * sin + dy * cos;
        let (slx, sly) = (lx * sx, ly * sy);
        let new_dx = slx * cos - sly * sin;
        let new_dy = slx * sin + sly * cos;
        let s = if (sx - sy).abs() < 1e-6 { sx } else { (sx * sy).sqrt() };
        crate::ops::transfer::scale_node_geometry(&mut next, s);
        next.x = oc[0] + new_dx - next.width / 2.0;
        next.y = oc[1] + new_dy - next.height / 2.0;
    }
    next.x += nc[0] - oc[0];
    next.y += nc[1] - oc[1];
    next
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
    fn a_merged_parent_cycle_resolves_to_its_lowest_group_in_any_selection_order() {
        let mut a = item("a-item", 0., 0.);
        a.group = Some("b-group".into());
        let mut b = item("b-item", 200., 0.);
        b.group = Some("a-group".into());
        let items = vec![a, b];
        let visible: Vec<&Node> = items.iter().collect();
        let groups: std::collections::BTreeMap<String, Group> = [
            ("a-group".to_owned(), Group { parent: Some("b-group".into()), ..Default::default() }),
            ("b-group".to_owned(), Group { parent: Some("a-group".into()), ..Default::default() }),
        ]
        .into_iter()
        .collect();
        let resolve = |order: [&str; 2]| {
            selected_group(&groups, &visible, &[], &[order[0].to_owned(), order[1].to_owned()])
                .map(|(group, _)| group.to_owned())
        };
        // A cycle makes each group hold both items, so the order must not pick the winner.
        assert_eq!(resolve(["b-item", "a-item"]).as_deref(), Some("a-group"));
        assert_eq!(resolve(["a-item", "b-item"]).as_deref(), Some("a-group"));

        // A child group hanging below the cycle is not part of it and resolves to itself.
        let mut c1 = item("c1", 0., 0.);
        c1.group = Some("c-group".into());
        let mut c2 = item("c2", 200., 0.);
        c2.group = Some("c-group".into());
        let mut groups = groups.clone();
        groups.insert("c-group".to_owned(), Group { parent: Some("b-group".into()), ..Default::default() });
        let visible: Vec<&Node> = vec![&c1, &c2];
        let selection = vec!["c1".to_owned(), "c2".to_owned()];
        assert_eq!(
            selected_group(&groups, &visible, &[], &selection).map(|(group, _)| group.to_owned()).as_deref(),
            Some("c-group"),
        );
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
        groups.insert("root".into(), Group { name: "Root".into(), parent: None, fill: None, ..Default::default() });
        groups.insert("mid".into(), Group { name: "Mid".into(), parent: Some("root".into()), fill: None, ..Default::default() });
        groups.insert("leaf".into(), Group { name: "Leaf".into(), parent: Some("mid".into()), fill: None, ..Default::default() });
        groups.insert("self".into(), Group { name: "Self".into(), parent: Some("self".into()), fill: None, ..Default::default() });
        groups.insert("c1".into(), Group { name: "C1".into(), parent: Some("c2".into()), fill: None, ..Default::default() });
        groups.insert("c2".into(), Group { name: "C2".into(), parent: Some("c1".into()), fill: None, ..Default::default() });
        groups.insert("t1".into(), Group { name: "T1".into(), parent: Some("t2".into()), fill: None, ..Default::default() });
        groups.insert("t2".into(), Group { name: "T2".into(), parent: Some("t3".into()), fill: None, ..Default::default() });
        groups.insert("t3".into(), Group { name: "T3".into(), parent: Some("t1".into()), fill: None, ..Default::default() });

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
    fn selected_group_prefers_the_deepest_matching_nested_group() {
        let mut groups = BTreeMap::new();
        groups.insert("a".into(), Group { name: "A".into(), parent: None, fill: None, ..Default::default() });
        groups.insert("b".into(), Group { name: "B".into(), parent: Some("a".into()), fill: None, ..Default::default() });
        groups.insert("c".into(), Group { name: "C".into(), parent: Some("b".into()), fill: None, ..Default::default() });
        let mut a = [item("a1", 0., 0.), item("a2", 10., 0.)];
        let mut b = [item("b1", 100., 0.), item("b2", 110., 0.)];
        let mut c = [item("c1", 200., 0.), item("c2", 210., 0.)];
        for it in &mut a { it.group = Some("a".into()); }
        for it in &mut b { it.group = Some("b".into()); }
        for it in &mut c { it.group = Some("c".into()); }
        let visible: Vec<&Node> = a.iter().chain(&b).chain(&c).collect();
        let ids = |nodes: &[&str]| nodes.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let resolve = |sel: &[&str]| selected_group(&groups, &visible, &[], &ids(sel)).map(|(gid, _)| gid);

        assert_eq!(resolve(&["a1", "a2", "b1", "b2", "c1", "c2"]), Some("a"), "whole outer group");
        assert_eq!(resolve(&["b1", "b2", "c1", "c2"]), Some("b"), "nested child group");
        assert_eq!(resolve(&["c1", "c2"]), Some("c"), "deepest nested group");
        assert_eq!(resolve(&["b1", "c1"]), None, "partial members of no group");
        assert_eq!(resolve(&["a1", "b1"]), None, "crossing nesting levels is not a group");
        assert_eq!(resolve(&["c1"]), None, "a single member is not a group");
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

    #[test]
    fn empty_groups_gc_across_delete_and_reparent_and_restore_on_undo() {
        let mut a = item("a", 0., 0.);
        a.group = Some("g-inner".into());
        let mut b = item("b", 120., 0.);
        b.group = Some("g-outer".into());
        let mut board = Board::from_items("GC", vec![a, b], 1).unwrap();
        board
            .commit(Command::PutGroups {
                groups: BTreeMap::from([
                    ("g-outer".into(), Group { name: "Outer".into(), ..Default::default() }),
                    ("g-inner".into(), Group { name: "Inner".into(), parent: Some("g-outer".into()), ..Default::default() }),
                ]),
            })
            .unwrap();
        assert_eq!(board.groups().len(), 2);

        // Moving `a` out of `g-inner` prunes `g-inner` automatically, while `g-outer` still holds `b`.
        let mut a_out = board.get("a").unwrap().clone();
        a_out.group = None;
        board.commit(Command::Put { items: vec![a_out] }).unwrap();
        assert!(!board.groups().contains_key("g-inner"));
        assert!(board.groups().contains_key("g-outer"));

        // Undo restores `g-inner` and `a.group` atomically.
        board.commit(Command::Undo).unwrap();
        assert!(board.groups().contains_key("g-inner"));
        assert_eq!(board.get("a").unwrap().group.as_deref(), Some("g-inner"));

        // Deleting both items cascades upward and deletes both `g-inner` and `g-outer` in one undo step.
        board.commit(Command::Delete { ids: vec!["a".into(), "b".into()] }).unwrap();
        assert!(board.groups().is_empty());

        board.commit(Command::Undo).unwrap();
        assert_eq!(board.groups().len(), 2);
        assert_eq!(board.get("a").unwrap().group.as_deref(), Some("g-inner"));
        assert_eq!(board.get("b").unwrap().group.as_deref(), Some("g-outer"));
    }

    #[test]
    fn delete_promotes_children_and_parent_transforms_propagate_once() {
        let gp = item("gp", 0., 0.);
        let mut p = item("p", 100., 100.);
        p.parent_id = Some("gp".into());
        let mut c = item("c", 120., 110.);
        c.parent_id = Some("p".into());
        let mut board = Board::from_items("Tree", vec![gp, p, c], 1).unwrap();

        // Moving `p` moves `c` along without double-applying when `p` is moved alone or with `c`.
        let mut p_moved = board.get("p").unwrap().clone();
        p_moved.x += 50.;
        p_moved.y -= 20.;
        board.commit(Command::Put { items: vec![p_moved] }).unwrap();
        assert_eq!((board.get("c").unwrap().x, board.get("c").unwrap().y), (170., 90.));

        let mut p_both = board.get("p").unwrap().clone();
        let mut c_both = board.get("c").unwrap().clone();
        p_both.x += 10.;
        c_both.x += 10.;
        board.commit(Command::Put { items: vec![p_both, c_both] }).unwrap();
        assert_eq!(board.get("c").unwrap().x, 180.);

        // Deleting `p` promotes `c` to `gp`, and Undo restores `p` + `c.parent_id`.
        board.commit(Command::Delete { ids: vec!["p".into()] }).unwrap();
        assert_eq!(board.get("c").unwrap().parent_id.as_deref(), Some("gp"));
        board.commit(Command::Undo).unwrap();
        assert_eq!(board.get("c").unwrap().parent_id.as_deref(), Some("p"));
    }

    #[test]
    fn set_undo_limit_caps_history_depth() {
        let mut board = Board::from_items("Undo", vec![item("a", 0., 0.)], 1).unwrap();
        board.set_undo_limit(10);
        for step in 1..=15 {
            let mut a = board.get("a").unwrap().clone();
            a.x = step as f64 * 10.;
            board.commit(Command::Put { items: vec![a] }).unwrap();
        }
        let mut undone = 0;
        while board.can_undo() {
            board.commit(Command::Undo).unwrap();
            undone += 1;
        }
        assert_eq!(undone, 10);
    }
}

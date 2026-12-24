//! Personal undo for shared boards. Each step remembers the before and after of
//! every field this person changed. A field goes back only while it still holds
//! this person's value, so undo never erases what someone else did later.
use super::{DEFAULT_UNDO_LIMIT, Editor, GROUP_FILLS, GROUP_LOCKS, GROUPS, GroupRecord, PARENTS, visible_group_fill};
use super::{TAG_SHAPE_KEY, TAG_SHAPES};
use anyhow::Result;
use loro::{LoroMap, LoroValue, ToJson, ValueOrContainer};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_CHANGES: usize = 200_000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const CHANGE_BYTES: usize = 160;
const EXISTS: &str = "true";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Target {
    Item { id: String, key: String },
    Exists { id: String },
    Group { id: String },
    GroupFill { id: String },
    GroupLock { id: String },
    ItemParent { id: String },
    Meta { key: &'static str },
}

#[derive(Debug, Clone)]
pub(crate) struct Change {
    target: Target,
    before: Option<String>,
    after: Option<String>,
    /// For a new item: a fingerprint of its fields, so a bulk add needs one
    /// change per item and later edits by others can still be spotted.
    stamp: Option<u64>,
    /// Fill present before the group record was added or removed. Used when
    /// the step did not change the fill, for example when it reused an orphan.
    group_fill: Option<Box<str>>,
}
impl Change {
    fn bytes(&self) -> usize {
        let target = match &self.target {
            Target::Item { id, key } => id.len() + key.len(),
            Target::Exists { id }
            | Target::Group { id }
            | Target::GroupFill { id }
            | Target::GroupLock { id }
            | Target::ItemParent { id } => id.len(),
            Target::Meta { .. } => 0,
        };
        let value = |v: &Option<String>| v.as_ref().map_or(0, String::len);
        CHANGE_BYTES
            + target
            + value(&self.before)
            + value(&self.after)
            + self.group_fill.as_ref().map_or(0, |fill| fill.len())
    }
    /// (value expected now, value to restore) for this direction.
    fn ends(&self, redo: bool) -> (&Option<String>, &Option<String>) {
        if redo {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        }
    }
}

/// Order-independent, so one field can be swapped without rereading the others.
fn field_hash(key: &str, value: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in key.bytes().chain([0]).chain(value.bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn group_fill_matches(value: Option<&ValueOrContainer>, expected: Option<&str>) -> bool {
    match value {
        None => expected.is_none(),
        Some(ValueOrContainer::Value(LoroValue::String(raw))) => expected == Some(raw.as_str()),
        _ => false,
    }
}

struct Step {
    changes: Vec<Change>,
    bytes: usize,
}
impl Step {
    fn new(mut changes: Vec<Change>) -> Self {
        changes.shrink_to_fit();
        let bytes = changes.iter().map(Change::bytes).sum();
        Self { changes, bytes }
    }
}

pub(crate) struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    open: Vec<Change>,
    index: HashMap<Target, usize>,
    grouped: bool,
    added_open: bool,
    max_steps: usize,
}
impl Default for History {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            open: Vec::new(),
            index: HashMap::new(),
            grouped: false,
            added_open: false,
            max_steps: DEFAULT_UNDO_LIMIT,
        }
    }
}
impl History {
    pub(crate) fn set_limit(&mut self, max_steps: usize) {
        self.max_steps = max_steps.max(1);
        let excess = self.undo.len().saturating_sub(self.max_steps);
        self.undo.drain(..excess);
    }
    pub(crate) fn can_undo(&self) -> bool {
        !self.undo.is_empty() || self.open.iter().any(|c| c.before != c.after)
    }
    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub(crate) fn all_changes(&self) -> impl Iterator<Item = &Change> {
        self.undo
            .iter()
            .chain(&self.redo)
            .flat_map(|step| step.changes.iter())
            .chain(&self.open)
    }
    fn add(&mut self, change: Change) {
        self.redo.clear();
        if let Some(&at) = self.index.get(&change.target) {
            self.open[at].after = change.after;
        } else {
            self.index.insert(change.target.clone(), self.open.len());
            self.open.push(change);
        }
    }
    /// Folds an edit into a new item of the open step, if there is one.
    fn restamp(&mut self, id: &str, key: &str, before: Option<&str>, after: Option<&str>) -> bool {
        if !self.added_open {
            return false;
        }
        let target = Target::Exists { id: id.to_string() };
        let Some(&at) = self.index.get(&target) else {
            return false;
        };
        let Some(stamp) = self.open[at].stamp else {
            return false;
        };
        let hash = |value: Option<&str>| value.map_or(0, |v| field_hash(key, v));
        self.open[at].stamp = Some(
            stamp
                .wrapping_sub(hash(before))
                .wrapping_add(hash(after)),
        );
        true
    }
    pub(crate) fn begin(&mut self) {
        self.close();
        self.grouped = true;
    }
    pub(crate) fn close(&mut self) {
        self.grouped = false;
        self.added_open = false;
        // A bulk edit must not leave its working memory behind.
        self.index = HashMap::new();
        let step: Vec<_> = std::mem::take(&mut self.open)
            .into_iter()
            .filter(|c| c.before != c.after)
            .collect();
        if step.is_empty() {
            return;
        }
        self.undo.push(Step::new(step));
        let mut total: usize = self.undo.iter().map(|s| s.changes.len()).sum();
        let mut bytes: usize = self.undo.iter().map(|s| s.bytes).sum();
        let mut drop = 0;
        while self.undo.len() - drop > 1
            && (self.undo.len() - drop > self.max_steps || total > MAX_CHANGES || bytes > MAX_BYTES)
        {
            total -= self.undo[drop].changes.len();
            bytes -= self.undo[drop].bytes;
            drop += 1;
        }
        self.undo.drain(..drop);
    }
    pub(crate) fn finish_command(&mut self) {
        if !self.grouped {
            self.close();
        }
    }
}

impl Editor {
    fn target_map(&self, target: &Target) -> LoroMap {
        match target {
            Target::Item { key, .. } if key == TAG_SHAPE_KEY => self.doc.get_map(TAG_SHAPES),
            Target::Item { id, .. } => self.doc.get_map(format!("studio:item:{id}")),
            Target::Exists { .. } => self.doc.get_map("studio:items"),
            Target::Group { .. } => self.doc.get_map(GROUPS),
            Target::GroupFill { .. } => self.doc.get_map(GROUP_FILLS),
            Target::GroupLock { .. } => self.doc.get_map(GROUP_LOCKS),
            Target::ItemParent { .. } => self.doc.get_map(PARENTS),
            Target::Meta { .. } => self.doc.get_map("studio"),
        }
    }
    fn read_target(&self, target: &Target) -> Option<String> {
        let map = self.target_map(target);
        let key = match target {
            Target::Item { id, key } if key == TAG_SHAPE_KEY => id.as_str(),
            Target::Item { key, .. } => key.as_str(),
            Target::Exists { id }
            | Target::Group { id }
            | Target::GroupFill { id }
            | Target::GroupLock { id }
            | Target::ItemParent { id } => id.as_str(),
            Target::Meta { key } => key,
        };
        let value = map.get(key)?;
        if matches!(target, Target::GroupFill { .. }) {
            return match value {
                ValueOrContainer::Value(LoroValue::String(raw)) => Some(raw.to_string()),
                _ => None,
            };
        }
        let value = value.get_deep_value().to_json_value();
        match target {
            Target::Exists { .. } => (value == Value::Bool(true)).then(|| EXISTS.to_string()),
            _ => value.as_str().map(str::to_string),
        }
    }
    fn write_target(&self, target: &Target, value: Option<&str>) -> Result<()> {
        let map = self.target_map(target);
        match (target, value) {
            (Target::Exists { id }, value) => map.insert(id, value.is_some())?,
            (Target::Item { id, key }, Some(value)) if key == TAG_SHAPE_KEY => map.insert(id, value)?,
            (Target::Item { id, key }, None) if key == TAG_SHAPE_KEY => map.delete(id)?,
            (Target::Item { key, .. }, Some(value)) => map.insert(key, value)?,
            (
                Target::Group { id }
                | Target::GroupFill { id }
                | Target::GroupLock { id }
                | Target::ItemParent { id },
                Some(value),
            ) => map.insert(id, value)?,
            (Target::Meta { key }, Some(value)) => map.insert(key, value)?,
            (Target::Item { key, .. }, None) => map.delete(key)?,
            (
                Target::Group { id }
                | Target::GroupFill { id }
                | Target::GroupLock { id }
                | Target::ItemParent { id },
                None,
            ) => map.delete(id)?,
            (Target::Meta { key }, None) => map.delete(key)?,
        }
        Ok(())
    }
    fn set(&mut self, target: Target, after: Option<String>) -> Result<()> {
        let before = self.read_target(&target);
        if before != after {
            self.write_target(&target, after.as_deref())?;
            if let Target::Item { id, key } = &target {
                if self
                    .history
                    .restamp(id, key, before.as_deref(), after.as_deref())
                {
                    return Ok(());
                }
            }
            let group_fill = match &target {
                Target::Group { id } if before.is_none() || after.is_none() => self
                    .read_target(&Target::GroupFill { id: id.clone() })
                    .map(String::into_boxed_str),
                _ => None,
            };
            self.history.add(Change {
                target,
                before,
                after,
                stamp: None,
                group_fill,
            });
        } else if let Target::GroupFill { id } | Target::GroupLock { id } | Target::ItemParent { id } =
            &target
            && after.is_none()
            && self.target_map(&target).get(id).is_some()
        {
            // An unreadable non-string entry has no restorable target value.
            self.write_target(&target, None)?;
        }
        Ok(())
    }
    fn item_stamp(&self, id: &str) -> u64 {
        let mut stamp = 0u64;
        self.doc
            .get_map(format!("studio:item:{id}"))
            .for_each(|key, value| {
                if let Some(text) = value.get_deep_value().to_json_value().as_str() {
                    stamp = stamp.wrapping_add(field_hash(key, text));
                }
            });
        if let Some(ValueOrContainer::Value(LoroValue::String(raw))) = self.doc.get_map(TAG_SHAPES).get(id) {
            stamp = stamp.wrapping_add(field_hash(TAG_SHAPE_KEY, raw.as_str()));
        }
        stamp
    }
    /// Writes a brand-new item as one history entry. Returns false when the id
    /// was used before, so the caller records each field as usual.
    pub(crate) fn add_new_item(
        &mut self,
        id: &str,
        fields: &serde_json::Map<String, Value>,
    ) -> Result<bool> {
        let target = Target::Exists { id: id.to_string() };
        let map = self.doc.get_map(format!("studio:item:{id}"));
        if self.read_target(&target).is_some() || !map.is_empty() {
            return Ok(false);
        }
        let mut stamp = 0u64;
        for (key, value) in fields {
            let text = serde_json::to_string(value)?;
            if key == TAG_SHAPE_KEY {
                self.doc.get_map(TAG_SHAPES).insert(id, text.as_str())?;
            } else {
                map.insert(key, text.as_str())?;
            }
            stamp = stamp.wrapping_add(field_hash(key, &text));
        }
        let after = Some(EXISTS.to_string());
        self.write_target(&target, after.as_deref())?;
        self.history.add(Change {
            target,
            before: None,
            after,
            stamp: Some(stamp),
            group_fill: None,
        });
        self.history.added_open = true;
        Ok(true)
    }
    pub(crate) fn set_field(&mut self, id: &str, key: &str, value: &Value) -> Result<()> {
        let target = Target::Item {
            id: id.to_string(),
            key: key.to_string(),
        };
        self.set(target, Some(serde_json::to_string(value)?))
    }
    pub(crate) fn clear_field(&mut self, id: &str, key: &str) -> Result<()> {
        self.set(Target::Item { id: id.to_string(), key: key.to_string() }, None)
    }
    pub(crate) fn set_exists(&mut self, id: &str, exists: bool) -> Result<()> {
        let target = Target::Exists { id: id.to_string() };
        self.set(target, exists.then(|| EXISTS.to_string()))
    }
    /// Write a group's record and its fill. A stored fill the model cannot read (invalid or a future style) reads
    /// as `fill: None`, so a rename or recolour through here replaces it; future styles use their own map.
    pub(crate) fn set_group(&mut self, id: &str, group: Option<&super::Group>) -> Result<()> {
        let record = group.map(|group| GroupRecord {
            name: group.name.clone(),
            parent: group.parent.clone(),
        });
        let fill = group
            .and_then(|group| group.fill.as_deref())
            .filter(|fill| visible_group_fill(fill));
        let record = record.as_ref().map(serde_json::to_string).transpose()?;
        let fill = fill.map(serde_json::to_string).transpose()?;
        let locked = group.is_some_and(|group| group.locked).then(|| "true".to_string());
        self.set(Target::Group { id: id.to_string() }, record)?;
        self.set(Target::GroupFill { id: id.to_string() }, fill)?;
        self.set(Target::GroupLock { id: id.to_string() }, locked)
    }
    /// Write or clear an item's parent in the `studio:parents` side map.
    pub(crate) fn set_parent(&mut self, id: &str, parent: Option<&str>) -> Result<()> {
        self.set(Target::ItemParent { id: id.to_string() }, parent.map(str::to_string))
    }
    pub(crate) fn set_meta<T: serde::Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        self.set(Target::Meta { key }, Some(serde_json::to_string(value)?))
    }

    /// Runs the newest step that still does something. Returns how many items or
    /// board fields were left alone because someone else changed them.
    pub(crate) fn step_history(&mut self, redo: bool) -> Result<usize> {
        self.history.close();
        loop {
            let stack = if redo {
                &mut self.history.redo
            } else {
                &mut self.history.undo
            };
            let Some(step) = stack.pop() else {
                return Ok(0);
            };
            let (done, kept) = self.replay(&step.changes, redo)?;
            let changed = !done.is_empty();
            if changed {
                if redo {
                    self.history.undo.push(Step::new(done));
                } else {
                    self.history.redo.push(Step::new(done));
                }
            }
            if changed || kept > 0 {
                return Ok(kept);
            }
        }
    }

    fn replay(&mut self, step: &[Change], redo: bool) -> Result<(Vec<Change>, usize)> {
        let mut fields: BTreeMap<&str, Vec<&Change>> = BTreeMap::new();
        for change in step {
            if let Target::Item { id, .. } = &change.target {
                fields.entry(id).or_default().push(change);
            }
        }
        let mut done = Vec::new();
        let mut kept = 0;
        let mut gone = HashSet::new();
        let mut held = HashSet::new();
        let mut listed = HashSet::new();
        for change in step {
            let Target::Exists { id } = &change.target else {
                continue;
            };
            listed.insert(id.as_str());
            let (_, to) = change.ends(redo);
            let current = self.read_target(&change.target);
            if current == *to {
                if to.is_none() {
                    gone.insert(id.as_str());
                }
                continue;
            }
            let stamp_differs = change.stamp.is_some_and(|s| s != self.item_stamp(id));
            if to.is_some() && stamp_differs {
                kept += 1;
            }
            if to.is_none() {
                let edited = stamp_differs
                    || fields.get(id.as_str()).is_some_and(|list| {
                        list.iter()
                            .any(|c| self.read_target(&c.target) != *c.ends(redo).0)
                    });
                if edited {
                    held.insert(id.as_str());
                    kept += 1;
                    continue;
                }
                gone.insert(id.as_str());
            }
            self.write_target(&change.target, to.as_deref())?;
            done.push(change.clone());
        }

        for (id, list) in fields {
            if held.contains(id) {
                continue;
            }
            if gone.contains(id) {
                // The fields stay in the document so redo can bring the item back.
                if done
                    .iter()
                    .any(|c| matches!(&c.target, Target::Exists { id: d } if d == id))
                {
                    done.extend(list.into_iter().cloned());
                }
                continue;
            }
            let exists = Target::Exists { id: id.to_string() };
            if self.read_target(&exists).is_none() {
                kept += 1;
                continue;
            }
            let mut plan = Vec::new();
            let mut settled = Vec::new();
            let mut conflict = false;
            for change in list {
                let (from, to) = change.ends(redo);
                let current = self.read_target(&change.target);
                if current == *to {
                    settled.push(change);
                } else if current == *from {
                    plan.push(change);
                } else {
                    conflict = true;
                }
            }
            if !plan.is_empty() && !self.plan_is_valid(id, &plan, redo) {
                plan.clear();
                conflict = true;
            }
            for change in &plan {
                self.write_target(&change.target, change.ends(redo).1.as_deref())?;
            }
            kept += usize::from(conflict);
            done.extend(plan.into_iter().cloned());
            // An added item needs all its fields to spot later edits by others.
            if listed.contains(id) {
                done.extend(settled.into_iter().cloned());
            }
        }

        let fills = self.doc.get_map(GROUP_FILLS);
        let fill_changes: HashMap<_, _> = step
            .iter()
            .filter_map(|change| match &change.target {
                Target::GroupFill { id } => Some((id.as_str(), change.ends(redo).0.as_deref())),
                _ => None,
            })
            .collect();
        // Check fill conflicts before either key changes. A group record being
        // removed must stay if it is needed to display a peer's newer fill.
        let mut held_groups = HashSet::new();
        for change in step {
            if let Target::Group { id } = &change.target
                && change.ends(redo).1.is_none()
            {
                let expected = fill_changes
                    .get(id.as_str())
                    .copied()
                    .unwrap_or(change.group_fill.as_deref());
                // A peer-cleared fill leaves nothing to display, so only a live fill holds the record.
                let current = fills.get(id);
                if current.is_some() && !group_fill_matches(current.as_ref(), expected) {
                    held_groups.insert(id.as_str());
                }
            }
        }
        for change in step {
            let (from, to) = change.ends(redo);
            if let Target::GroupFill { id } = &change.target {
                let current = fills.get(id);
                if group_fill_matches(current.as_ref(), from.as_deref()) {
                    self.write_target(&change.target, to.as_deref())?;
                    done.push(change.clone());
                } else if !group_fill_matches(current.as_ref(), to.as_deref()) {
                    kept += 1;
                }
                continue;
            }
            if !matches!(
                change.target,
                Target::Meta { .. }
                    | Target::Group { .. }
                    | Target::GroupLock { .. }
                    | Target::ItemParent { .. }
            ) {
                continue;
            }
            let current = self.read_target(&change.target);
            let held = match &change.target {
                Target::Group { id } => held_groups.contains(id.as_str()),
                // A kept item keeps its parent; a parent that would close a loop is refused.
                Target::ItemParent { id } => {
                    held.contains(id.as_str())
                        || to.as_deref().is_some_and(|parent| self.parent_would_cycle(id, parent))
                }
                _ => false,
            };
            if current == *from && !held {
                self.write_target(&change.target, to.as_deref())?;
                done.push(change.clone());
            } else if current != *to {
                kept += 1;
            }
        }
        Ok((done, kept))
    }

    fn plan_is_valid(&self, id: &str, plan: &[&Change], redo: bool) -> bool {
        let map = self.doc.get_map(format!("studio:item:{id}"));
        let mut value = map.get_deep_value().to_json_value();
        let Some(fields) = value.as_object_mut() else {
            return false;
        };
        for change in plan {
            let Target::Item { key, .. } = &change.target else {
                continue;
            };
            // Tag shapes live in a side map. Unknown values there use the pill fallback on read.
            if key == TAG_SHAPE_KEY {
                continue;
            }
            match change.ends(redo).1 {
                Some(next) => fields.insert(key.clone(), Value::String(next.clone())),
                None => fields.remove(key),
            };
        }
        Self::parse_item(value).is_ok()
    }

    /// Every link descriptor still reachable from the undo/redo window or a listed item's current fields.
    pub fn history_links(&self) -> Vec<super::LinkedImage> {
        self.history_link_items().unwrap_or_default().into_iter().map(|(_, link)| link).collect()
    }

    /// Link descriptors and their item IDs in the undo/redo window. The item is part of local authority.
    pub fn history_link_items(&self) -> Result<Vec<(String, super::LinkedImage)>> {
        let mut out = Vec::new();
        let mut add = |id: &str, raw: &str| -> Result<()> {
            if let Some(link) = serde_json::from_str::<Option<super::LinkedImage>>(raw)? {
                link.validate_fields()?;
                out.push((id.to_owned(), link));
            }
            Ok(())
        };
        let mut item_ids = HashSet::new();
        for change in self.history.all_changes() {
            if let Target::Exists { id } = &change.target {
                item_ids.insert(id.as_str());
            }
            if let Target::Item { id, key } = &change.target {
                item_ids.insert(id.as_str());
                if key == "linkedImage" {
                    for raw in [&change.before, &change.after].into_iter().flatten() {
                        add(id, raw)?;
                    }
                }
            }
        }
        for id in item_ids {
            let map = self.doc.get_map(format!("studio:item:{id}"));
            if let Some(val) = map.get("linkedImage") {
                let value = val.get_deep_value().to_json_value();
                add(id, value.as_str().ok_or_else(|| anyhow::anyhow!("Invalid history descriptor"))?)?;
            }
        }
        Ok(out)
    }

    /// The subset of [`Self::history_assets`] whose original bytes an undo/redo step may still need
    /// locally: hashes of items that may have been embedded at some point in the window. A hash
    /// used only by items that are linked now and never lost or gained a descriptor in the window
    /// is left out (its preview, from `history_links`, is kept instead). Deleted items, items with
    /// any embed/link transition and replaced hashes stay required (conservative).
    pub fn history_embedded_assets(&self) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        let mut hashes: std::collections::BTreeMap<&str, std::collections::BTreeSet<String>> =
            std::collections::BTreeMap::new();
        let mut transitions: HashSet<&str> = HashSet::new();
        for change in self.history.all_changes() {
            match &change.target {
                Target::Exists { id } => {
                    hashes.entry(id.as_str()).or_default();
                }
                Target::Item { id, key } => {
                    let set = hashes.entry(id.as_str()).or_default();
                    if key == "asset" {
                        for raw in [&change.before, &change.after].into_iter().flatten() {
                            if let Ok(Some(hash)) = serde_json::from_str::<Option<String>>(raw)
                                && !hash.is_empty()
                            {
                                set.insert(hash);
                            }
                        }
                    } else if key == "linkedImage" {
                        let side = |raw: &Option<String>| {
                            raw.as_deref()
                                .and_then(|r| serde_json::from_str::<Option<super::LinkedImage>>(r).ok())
                                .flatten()
                                .is_some()
                        };
                        if !(side(&change.before) && side(&change.after)) {
                            transitions.insert(id.as_str());
                        }
                    }
                }
                Target::Meta { key: "sources" } => {
                    for raw in [&change.before, &change.after].into_iter().flatten() {
                        if let Ok(sources) = serde_json::from_str::<Vec<super::Source>>(raw) {
                            out.extend(sources.into_iter().map(|s| s.asset).filter(|a| !a.is_empty()));
                        }
                    }
                }
                _ => {}
            }
        }
        for (id, mut set) in hashes {
            let map = self.doc.get_map(format!("studio:item:{id}"));
            let live = |key: &str| {
                map.get(key)
                    .and_then(|v| v.get_deep_value().to_json_value().as_str().map(str::to_owned))
            };
            if let Some(hash) = live("asset").and_then(|r| serde_json::from_str::<Option<String>>(&r).ok()).flatten()
                && !hash.is_empty()
            {
                set.insert(hash);
            }
            let link = live("linkedImage")
                .and_then(|r| serde_json::from_str::<Option<super::LinkedImage>>(&r).ok())
                .flatten();
            if let Some(link) = link
                && !transitions.contains(id)
            {
                set.remove(&link.for_asset);
            }
            out.extend(set);
        }
        out
    }

    /// Return every asset hash referenced by the in-memory undo/redo/open history window.
    /// Includes the preview hash of every link descriptor in that window.
    pub fn history_assets(&self) -> std::collections::BTreeSet<String> {
        let mut out: std::collections::BTreeSet<String> =
            self.history_links().into_iter().map(|l| l.preview).collect();
        let mut item_ids = HashSet::new();
        for change in self.history.all_changes() {
            match &change.target {
                Target::Exists { id } => {
                    item_ids.insert(id.as_str());
                }
                Target::Item { id, key } => {
                    item_ids.insert(id.as_str());
                    if key == "asset" {
                        for raw in [&change.before, &change.after].into_iter().flatten() {
                            if let Ok(Some(hash)) = serde_json::from_str::<Option<String>>(raw)
                                && !hash.is_empty()
                            {
                                out.insert(hash);
                            }
                        }
                    }
                }
                Target::Meta { key: "sources" } => {
                    for raw in [&change.before, &change.after].into_iter().flatten() {
                        if let Ok(sources) = serde_json::from_str::<Vec<super::Source>>(raw) {
                            for src in sources {
                                if !src.asset.is_empty() {
                                    out.insert(src.asset);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for id in item_ids {
            let map = self.doc.get_map(format!("studio:item:{id}"));
            if let Some(val) = map.get("asset")
                && let Some(raw) = val.get_deep_value().to_json_value().as_str()
                && let Ok(Some(hash)) = serde_json::from_str::<Option<String>>(raw)
                && !hash.is_empty()
            {
                out.insert(hash);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn node(id: &str) -> Node {
        serde_json::from_value(serde_json::json!({"id":id,"kind":"rectangle","x":0,"y":0,"width":100,"height":80,"rotation":0,"opacity":1,"z":0,"locked":false,"name":"Shape","fill":"#ffffff","stroke":"#000000","strokeWidth":2,"text":"","fontSize":24,"points":[],"asset":null,"url":null,"comment":""})).unwrap()
    }
    fn patch(id: &str, field: &str, value: f64) -> Command {
        Command::Patch {
            ids: vec![id.into()],
            fields: serde_json::Map::from_iter([(field.into(), Value::from(value))]),
        }
    }
    fn add(e: &mut Editor, id: &str) {
        e.execute(Command::Put {
            items: vec![node(id)],
        })
        .unwrap();
    }
    fn sync(a: &mut Editor, b: &mut Editor) {
        a.merge(&b.snapshot().unwrap()).unwrap();
        b.merge(&a.snapshot().unwrap()).unwrap();
    }
    fn pair(ids: &[&str]) -> (Editor, Editor) {
        let mut seed = Editor::new("shared", "Board").unwrap();
        for id in ids {
            add(&mut seed, id);
        }
        let bytes = seed.snapshot().unwrap();
        (
            Editor::from_snapshot(&bytes).unwrap(),
            Editor::from_snapshot(&bytes).unwrap(),
        )
    }
    fn get(e: &Editor, id: &str) -> Option<Node> {
        e.view().unwrap().items.into_iter().find(|n| n.id == id)
    }
    fn undo(e: &mut Editor) -> usize {
        e.execute_delta(Command::Undo).unwrap().kept
    }
    fn redo(e: &mut Editor) -> usize {
        e.execute_delta(Command::Redo).unwrap().kept
    }

    #[test]
    fn undo_touches_only_my_items() {
        let (mut a, mut b) = pair(&["one", "two"]);
        a.execute(patch("one", "x", 10.)).unwrap();
        b.execute(patch("two", "x", 20.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 0);
        assert_eq!(get(&a, "one").unwrap().x, 0.);
        assert_eq!(get(&a, "two").unwrap().x, 20.);
    }

    #[test]
    fn undo_keeps_a_newer_edit_of_the_same_field() {
        let (mut a, mut b) = pair(&["one"]);
        a.execute(patch("one", "x", 10.)).unwrap();
        sync(&mut a, &mut b);
        b.execute(patch("one", "x", 20.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 1);
        assert_eq!(get(&a, "one").unwrap().x, 20.);
        assert!(!a.view().unwrap().redo);
        assert_eq!(undo(&mut b), 0);
        assert_eq!(get(&b, "one").unwrap().x, 10.);
    }

    #[test]
    fn undo_reverts_my_field_and_keeps_their_other_field() {
        let (mut a, mut b) = pair(&["one"]);
        a.execute(patch("one", "x", 10.)).unwrap();
        sync(&mut a, &mut b);
        b.execute(patch("one", "opacity", 0.5)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 0);
        let item = get(&a, "one").unwrap();
        assert_eq!((item.x, item.opacity), (0., 0.5));
        assert_eq!(redo(&mut a), 0);
        assert_eq!(get(&a, "one").unwrap().x, 10.);
    }

    #[test]
    fn undoing_a_delete_keeps_later_edits() {
        let (mut a, mut b) = pair(&["one"]);
        b.execute(patch("one", "x", 30.)).unwrap();
        a.execute(Command::Delete {
            ids: vec!["one".into()],
        })
        .unwrap();
        sync(&mut a, &mut b);
        assert!(get(&a, "one").is_none());
        assert_eq!(undo(&mut a), 0);
        assert_eq!(get(&a, "one").unwrap().x, 30.);
    }

    #[test]
    fn added_item_stays_when_someone_edited_it() {
        let (mut a, mut b) = pair(&[]);
        add(&mut a, "new");
        sync(&mut a, &mut b);
        b.execute(patch("new", "x", 40.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 1);
        assert_eq!(get(&a, "new").unwrap().x, 40.);
    }

    #[test]
    fn untouched_added_item_undoes_and_redoes_repeatedly() {
        let (mut a, mut b) = pair(&[]);
        add(&mut a, "new");
        sync(&mut a, &mut b);
        for _ in 0..2 {
            assert_eq!(undo(&mut a), 0);
            assert!(get(&a, "new").is_none());
            assert_eq!(redo(&mut a), 0);
            assert!(get(&a, "new").is_some());
        }
        sync(&mut a, &mut b);
        b.execute(patch("new", "x", 40.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 1);
        assert!(get(&a, "new").is_some());
    }

    #[test]
    fn bulk_add_keeps_one_change_per_item() {
        let mut e = Editor::new("solo", "Board").unwrap();
        let items = vec![node("one"), node("two")];
        e.execute(Command::Put { items }).unwrap();
        assert_eq!(e.history.undo[0].changes.len(), 2);
        assert_eq!(undo(&mut e), 0);
        assert!(e.view().unwrap().items.is_empty());
        assert_eq!(redo(&mut e), 0);
        assert_eq!(e.view().unwrap().items.len(), 2);
    }

    #[test]
    fn item_added_and_edited_in_one_group_undoes_cleanly() {
        let (mut a, mut b) = pair(&[]);
        a.begin_undo_group().unwrap();
        add(&mut a, "new");
        a.execute(patch("new", "x", 5.)).unwrap();
        a.end_undo_group();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 0);
        assert!(get(&a, "new").is_none());
        assert_eq!(redo(&mut a), 0);
        assert_eq!(get(&a, "new").unwrap().x, 5.);
        sync(&mut a, &mut b);
        b.execute(patch("new", "y", 7.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 1);
        assert_eq!(get(&a, "new").unwrap().y, 7.);
    }

    #[test]
    fn undoing_later_edit_then_add_removes_the_item() {
        let mut e = Editor::new("solo", "Board").unwrap();
        add(&mut e, "new");
        e.execute(patch("new", "x", 5.)).unwrap();
        assert_eq!(undo(&mut e), 0);
        assert_eq!(undo(&mut e), 0);
        assert!(get(&e, "new").is_none());
    }

    #[test]
    fn redo_survives_remote_edits_but_not_overwrites() {
        let (mut a, mut b) = pair(&["one", "two"]);
        a.execute(patch("one", "x", 10.)).unwrap();
        undo(&mut a);
        sync(&mut a, &mut b);
        b.execute(patch("two", "x", 5.)).unwrap();
        sync(&mut a, &mut b);
        assert!(a.view().unwrap().redo);
        assert_eq!(redo(&mut a), 0);
        assert_eq!(get(&a, "one").unwrap().x, 10.);
        undo(&mut a);
        sync(&mut a, &mut b);
        b.execute(patch("one", "x", 7.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(redo(&mut a), 1);
        assert_eq!(get(&a, "one").unwrap().x, 7.);
    }

    #[test]
    fn remote_edits_are_not_on_my_stack() {
        let (mut a, mut b) = pair(&["one"]);
        b.execute(patch("one", "x", 10.)).unwrap();
        sync(&mut a, &mut b);
        assert!(!a.view().unwrap().undo);
        assert_eq!(undo(&mut a), 0);
        assert_eq!(get(&a, "one").unwrap().x, 10.);
    }

    #[test]
    fn item_deleted_by_someone_else_stays_deleted() {
        let (mut a, mut b) = pair(&["one"]);
        a.execute(patch("one", "x", 10.)).unwrap();
        sync(&mut a, &mut b);
        b.execute(Command::Delete {
            ids: vec!["one".into()],
        })
        .unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 1);
        assert!(get(&a, "one").is_none());
    }

    #[test]
    fn both_people_undoing_converge() {
        let (mut a, mut b) = pair(&["one"]);
        a.execute(patch("one", "x", 10.)).unwrap();
        sync(&mut a, &mut b);
        b.execute(patch("one", "x", 20.)).unwrap();
        sync(&mut a, &mut b);
        undo(&mut a);
        undo(&mut b);
        sync(&mut a, &mut b);
        assert_eq!(a.view().unwrap().items, b.view().unwrap().items);
        assert_eq!(get(&a, "one").unwrap().x, 10.);
    }

    #[test]
    fn partial_group_redoes_only_what_was_undone() {
        let (mut a, mut b) = pair(&["one", "two"]);
        a.begin_undo_group().unwrap();
        a.execute(patch("one", "x", 1.)).unwrap();
        a.execute(patch("two", "x", 2.)).unwrap();
        a.end_undo_group();
        sync(&mut a, &mut b);
        b.execute(patch("two", "x", 9.)).unwrap();
        sync(&mut a, &mut b);
        assert_eq!(undo(&mut a), 1);
        assert_eq!(get(&a, "one").unwrap().x, 0.);
        assert_eq!(get(&a, "two").unwrap().x, 9.);
        assert_eq!(redo(&mut a), 0);
        assert_eq!(get(&a, "one").unwrap().x, 1.);
        assert_eq!(get(&a, "two").unwrap().x, 9.);
    }

    #[test]
    fn a_new_edit_clears_redo_and_undo_closes_an_open_group() {
        let mut e = Editor::new("solo", "Board").unwrap();
        add(&mut e, "one");
        e.begin_undo_group().unwrap();
        e.execute(patch("one", "x", 1.)).unwrap();
        assert_eq!(undo(&mut e), 0);
        assert_eq!(get(&e, "one").unwrap().x, 0.);
        assert!(e.view().unwrap().redo);
        e.execute(patch("one", "y", 2.)).unwrap();
        assert!(!e.view().unwrap().redo);
    }

    #[test]
    fn undo_limit_defaults_to_200_and_clamps() {
        let mut e = Editor::new("b", "B").unwrap();
        e.execute(Command::Put { items: vec![node("one")] }).unwrap();
        for i in 0..250 {
            e.execute_delta(patch("one", "x", f64::from(i))).unwrap();
        }
        assert_eq!(e.history.undo.len(), 200);
        e.set_undo_limit(3);
        assert_eq!(e.history.undo.len(), 10, "clamped to at least 10");
        e.set_undo_limit(100_000);
        for i in 0..2100 {
            e.execute_delta(patch("one", "y", f64::from(i))).unwrap();
        }
        assert_eq!(e.history.undo.len(), 2000);
    }

    #[test]
    fn group_lock_lives_in_side_map_and_undoes() {
        let mut e = Editor::new("b", "B").unwrap();
        let group = Group { name: "G".into(), locked: true, ..Group::default() };
        e.execute(Command::PutGroups { groups: [("g".into(), group)].into() }).unwrap();
        assert!(e.view().unwrap().groups["g"].locked);
        let record = e.doc.get_map(GROUPS).get("g").unwrap().get_deep_value().to_json_value();
        assert_eq!(record, Value::String(r#"{"name":"G","parent":null}"#.into()));
        let unlocked = Group { name: "G".into(), ..Group::default() };
        e.execute(Command::PutGroups { groups: [("g".into(), unlocked)].into() }).unwrap();
        assert!(e.doc.get_map(GROUP_LOCKS).get("g").is_none(), "unlock deletes the entry");
        e.execute(Command::Undo).unwrap();
        assert!(e.view().unwrap().groups["g"].locked);
        e.execute(Command::DeleteGroups { ids: vec!["g".into()] }).unwrap();
        assert!(e.doc.get_map(GROUP_LOCKS).get("g").is_none(), "delete clears the lock");
        // Orphan and invalid entries are ignored.
        e.doc.get_map(GROUP_LOCKS).insert("ghost", "true").unwrap();
        e.doc.get_map(GROUP_LOCKS).insert("g2", "yes").unwrap();
        e.execute(Command::PutGroups { groups: [("g2".into(), Group::default())].into() }).unwrap();
        let view = e.view().unwrap();
        assert!(!view.groups.contains_key("ghost") && !view.groups["g2"].locked);
    }

    #[test]
    fn item_parent_lives_in_side_map_with_cycle_check_and_undo() {
        let mut e = Editor::new("b", "B").unwrap();
        let mut child = node("child");
        child.parent_id = Some("parent".into());
        e.execute(Command::Put { items: vec![node("parent"), child] }).unwrap();
        let view = e.view().unwrap();
        let read = view.items.iter().find(|n| n.id == "child").unwrap();
        assert_eq!(read.parent_id.as_deref(), Some("parent"));
        assert!(e.doc.get_map("studio:item:child").get("parentId").is_none(), "never stored on the item");
        assert_eq!(
            e.doc.get_map(PARENTS).get("child").unwrap().get_deep_value().to_json_value(),
            Value::String("parent".into())
        );
        // parent -> child would loop.
        let err = e
            .execute(Command::Patch {
                ids: vec!["parent".into()],
                fields: serde_json::Map::from_iter([("parentId".into(), Value::from("child"))]),
            })
            .unwrap_err();
        assert!(err.to_string().contains("Cycle"));
        e.execute(Command::Patch {
            ids: vec!["child".into()],
            fields: serde_json::Map::from_iter([("parentId".into(), Value::Null)]),
        })
        .unwrap();
        assert!(e.doc.get_map(PARENTS).get("child").is_none());
        e.execute(Command::Undo).unwrap();
        let view = e.view().unwrap();
        assert_eq!(view.items.iter().find(|n| n.id == "child").unwrap().parent_id.as_deref(), Some("parent"));
        // An orphan entry (parent not on the board) reads as no parent.
        e.execute(Command::Delete { ids: vec!["parent".into()] }).unwrap();
        let view = e.view().unwrap();
        assert_eq!(view.items.iter().find(|n| n.id == "child").unwrap().parent_id, None);
    }
}

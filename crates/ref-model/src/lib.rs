//! Typed, IO-free board document. Each item field is an independent LWW register.
use loro::{CommitOptions, ExportMode, LoroDoc, LoroMap, ToJson, UndoManager, VersionVector};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub mod templates;
pub mod text;
pub use text::{Align, Para, Span, TextFmt};
pub type BlobHash = String;
pub type ItemId = String;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Owner,
    Editor,
    Viewer,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ItemKind {
    Image {
        hash: BlobHash,
        w: u32,
        h: u32,
        name: String,
    },
    Text {
        text: String,
        size: f32,
        color: [u8; 4],
        bold: bool,
        #[serde(default)]
        background: Option<[u8; 4]>,
        #[serde(default)]
        box_size: Option<[f32; 2]>,
        /// rich formatting (PureRef notes); default = plain text
        #[serde(default, skip_serializing_if = "TextFmt::is_plain")]
        fmt: TextFmt,
    },
    Swatch {
        rgba: [u8; 4],
        label: String,
    },
    Chip {
        text: String,
        highlight: bool,
    },
    Panel {
        title: String,
        hint: String,
        w: f64,
        h: f64,
    },
    Page {
        title: String,
        w: f64,
        h: f64,
    },
    /// freehand pen stroke (Draw); points in base units from the box's top-left
    Stroke {
        points: Vec<[f32; 2]>,
        rgba: [u8; 4],
        width: f32,
    },
    /// Hand-drawn vector reaction sticker ("thumbsup", "fire", "heart", "fix", "check", "eyes").
    Sticker {
        kind: String,
        #[serde(default = "default_sticker_dim")]
        w: f64,
        #[serde(default = "default_sticker_dim")]
        h: f64,
    },
    /// Interactive feedback table with priority cell fills.
    Table {
        #[serde(default)]
        title: String,
        col_widths: Vec<f64>,
        row_heights: Vec<f64>,
        rows: Vec<Vec<TableCell>>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCell {
    pub text: String,
    #[serde(default)]
    pub fill: Option<[u8; 4]>,
}
fn default_sticker_dim() -> f64 {
    180.0
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub rotation: f64,
    pub flip_x: bool,
    pub flip_y: bool,
}
impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.,
            y: 0.,
            scale: 1.,
            rotation: 0.,
            flip_x: false,
            flip_y: false,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub kind: ItemKind,
    pub tf: Transform,
    pub crop: Option<[f32; 4]>,
    pub grayscale: bool,
    pub opacity: f32,
    pub z: f64,
    pub locked: bool,
    pub parent: Option<ItemId>,
    /// original file path or URL of an image ("" = unknown)
    #[serde(default)]
    pub source: String,
    /// when the item was added, unix ms (0 = unknown, older boards)
    #[serde(default)]
    pub added: f64,
    /// note shown on hover (PureRef comments)
    #[serde(default)]
    pub comment: String,
    /// nearest-neighbour sampling instead of bilinear
    #[serde(default)]
    pub nearest: bool,
    /// enclosing groups, outermost first; members of one group move together
    #[serde(default)]
    pub groups: Vec<String>,
    /// Independent positive local-axis scales, multiplied by `tf.scale`.
    /// Mirrors remain in `tf.flip_x/y`; this does not represent shear.
    #[serde(default = "default_stretch")]
    pub stretch: [f64; 2],
}
fn default_stretch() -> [f64; 2] {
    [1.0, 1.0]
}
/// Fields added after the first release: missing keys read as defaults.
const LATE_FIELDS: [&str; 6] = ["source", "added", "comment", "nearest", "groups", "stretch"];
impl Item {
    pub fn new(kind: ItemKind) -> Self {
        let added = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0., |d| d.as_millis() as f64);
        Self {
            id: uuid::Uuid::now_v7().to_string(),
            kind,
            tf: Transform::default(),
            crop: None,
            grayscale: false,
            opacity: 1.,
            z: 0.,
            locked: false,
            parent: None,
            source: String::new(),
            added,
            comment: String::new(),
            nearest: false,
            groups: Vec::new(),
            stretch: default_stretch(),
        }
    }
}

pub struct Board {
    doc: LoroDoc,
    undo: UndoManager,
    revision: u64,
    emitted: VersionVector,
    updates: Vec<Vec<u8>>,
    pending_hashes: BTreeSet<String>,
}
fn read<T: serde::de::DeserializeOwned>(map: &LoroMap, key: &str) -> Option<T> {
    let value = map.get(key)?.get_deep_value().to_json_value();
    serde_json::from_str(value.as_str()?).ok()
}
fn write<T: Serialize>(map: &LoroMap, key: &str, value: &T) {
    map.insert(
        key,
        serde_json::to_string(value).expect("finite document value"),
    )
    .expect("attached map");
}
impl Board {
    fn wrap(doc: LoroDoc) -> Self {
        let mut undo = UndoManager::new(&doc);
        undo.add_exclude_origin_prefix("blob-history");
        undo.group_start().expect("undo group");
        Self {
            emitted: doc.oplog_vv(),
            doc,
            undo,
            revision: 0,
            updates: Vec::new(),
            pending_hashes: BTreeSet::new(),
        }
    }
    pub fn new(board_id: &str, title: &str) -> Self {
        let doc = LoroDoc::new();
        write(&doc.get_map("board"), "id", &board_id);
        write(&doc.get_map("board"), "title", &title);
        doc.commit();
        Self::wrap(doc)
    }
    pub fn board_id(&self) -> String {
        read(&self.doc.get_map("board"), "id").unwrap_or_default()
    }
    pub fn title(&self) -> String {
        read(&self.doc.get_map("board"), "title").unwrap_or_default()
    }
    pub fn set_title(&mut self, t: &str) {
        write(&self.doc.get_map("board"), "title", &t);
        self.revision += 1;
    }
    /// Retain the original `.pur` blob, including arbitrary source affines.
    /// Rendering only supports rotation and independent-axis scaling; source
    /// patching must use this original document rather than reconstructing it.
    pub fn set_pur_source(&mut self, hash: &str) {
        self.pending_hashes.insert(hash.to_owned());
        write(&self.doc.get_map("board"), "pur_source", &hash);
        self.revision += 1;
    }
    pub fn pur_source(&self) -> Option<String> {
        read(&self.doc.get_map("board"), "pur_source")
    }
    /// Record a write-once import baseline, never updated by live item edits.
    /// Its image blob is retained even if the live item is removed/replaced.
    pub fn set_pur_item(&mut self, id: &str, source_id: i64, baseline: &Item) {
        if self.pur_item(id).is_some() {
            return;
        }
        if let ItemKind::Image { hash, .. } = &baseline.kind {
            self.pending_hashes.insert(hash.clone());
        }
        write(&self.doc.get_map("pur_items"), id, &(source_id, baseline));
        self.revision += 1;
    }
    pub fn pur_item(&self, id: &str) -> Option<(i64, Item)> {
        read(&self.doc.get_map("pur_items"), id)
    }
    pub fn items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        self.doc.get_map("items").for_each(|id, _| {
            if let Some(item) = self.item(id) {
                items.push(item);
            }
        });
        items.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
        items
    }
    pub fn item(&self, id: &str) -> Option<Item> {
        if !read::<bool>(&self.doc.get_map("items"), id).unwrap_or(false) {
            return None;
        }
        let m = self.doc.get_map(format!("item:{id}"));
        let tf = Transform {
            x: read(&m, "x")?,
            y: read(&m, "y")?,
            scale: read(&m, "scale")?,
            rotation: read(&m, "rotation")?,
            flip_x: read(&m, "flip_x")?,
            flip_y: read(&m, "flip_y")?,
        };
        Some(Item {
            id: id.into(),
            kind: read(&m, "kind")?,
            tf,
            crop: read(&m, "crop")?,
            grayscale: read(&m, "grayscale")?,
            opacity: read(&m, "opacity")?,
            z: read(&m, "z")?,
            locked: read(&m, "locked")?,
            parent: read(&m, "parent")?,
            source: read(&m, "source").unwrap_or_default(),
            added: read(&m, "added").unwrap_or_default(),
            comment: read(&m, "comment").unwrap_or_default(),
            nearest: read(&m, "nearest").unwrap_or_default(),
            groups: read(&m, "groups").unwrap_or_default(),
            stretch: read(&m, "stretch").unwrap_or_else(default_stretch),
        })
    }
    pub fn upsert(&mut self, item: &Item) {
        if let ItemKind::Image { hash, .. } = &item.kind {
            self.pending_hashes.insert(hash.clone());
        }
        let m = self.doc.get_map(format!("item:{}", item.id));
        let value = serde_json::to_value(item).expect("item serialization");
        for key in [
            "kind",
            "crop",
            "grayscale",
            "opacity",
            "z",
            "locked",
            "parent",
        ] {
            write(&m, key, &value[key]);
        }
        // late fields are written only when they differ from what is stored,
        // so plain edits do not grow the doc (or the undo step) with defaults
        for key in LATE_FIELDS {
            let stored = m.get(key).map(|v| v.get_deep_value().to_json_value());
            let want = serde_json::to_string(&value[key]).expect("finite document value");
            let default_like = matches!(&value[key], serde_json::Value::String(s) if s.is_empty())
                || value[key] == serde_json::json!(false)
                || value[key] == serde_json::json!(0.0)
                || value[key] == serde_json::json!([])
                || (key == "stretch" && value[key] == serde_json::json!([1.0, 1.0]));
            match stored {
                Some(v) if v.as_str() == Some(want.as_str()) => {}
                None if default_like => {}
                _ => write(&m, key, &value[key]),
            }
        }
        self.set_tf_fields(&item.id, &item.tf);
        write(&self.doc.get_map("items"), &item.id, &true);
        self.revision += 1;
    }
    fn set_tf_fields(&self, id: &str, tf: &Transform) {
        let m = self.doc.get_map(format!("item:{id}"));
        let value = serde_json::to_value(tf).expect("transform serialization");
        for key in ["x", "y", "scale", "rotation", "flip_x", "flip_y"] {
            write(&m, key, &value[key]);
        }
    }
    pub fn set_tf(&mut self, id: &str, tf: &Transform) {
        if self.item(id).is_some() {
            self.set_tf_fields(id, tf);
            self.revision += 1;
        }
    }
    pub fn remove(&mut self, id: &str) {
        write(&self.doc.get_map("items"), id, &false);
        self.revision += 1;
    }
    pub fn members(&self) -> Vec<(String, Role)> {
        let mut result = Vec::new();
        let m = self.doc.get_map("members");
        m.for_each(|id, _| {
            if let Some(Some(role)) = read::<Option<Role>>(&m, id) {
                result.push((id.to_owned(), role));
            }
        });
        result.sort_by(|a, b| a.0.cmp(&b.0));
        result
    }
    pub fn set_member(&mut self, user_id: &str, role: Option<Role>) {
        write(&self.doc.get_map("members"), user_id, &role);
        self.revision += 1;
    }
    pub fn blob_hashes(&self) -> BTreeSet<BlobHash> {
        let mut result = self.pending_hashes.clone();
        self.doc.get_map("blobs").for_each(|hash, _| {
            result.insert(hash.into());
        });
        result
    }
    /// Blob hashes currently referenced by live items, the import source, or import baselines.
    pub fn live_blob_hashes(&self) -> BTreeSet<BlobHash> {
        let mut result = BTreeSet::new();
        for item in self.items() {
            if let ItemKind::Image { hash, .. } = item.kind {
                result.insert(hash);
            }
        }
        if let Some(source) = self.pur_source() {
            result.insert(source);
        }
        let pur_items = self.doc.get_map("pur_items");
        pur_items.for_each(|id, _| {
            if let Some((_, baseline)) = self.pur_item(id)
                && let ItemKind::Image { hash, .. } = baseline.kind
            {
                result.insert(hash);
            }
        });
        result
    }
    pub fn commit(&mut self) {
        self.doc.commit();
        self.undo.group_end();
        if !self.pending_hashes.is_empty() {
            for hash in std::mem::take(&mut self.pending_hashes) {
                self.doc
                    .get_map("blobs")
                    .insert(&hash, true)
                    .expect("blob history");
            }
            self.doc
                .commit_with(CommitOptions::new().origin("blob-history"));
        }
        self.emit();
        self.undo.group_start().expect("undo group");
    }
    fn emit(&mut self) {
        let current = self.doc.oplog_vv();
        if current != self.emitted {
            self.updates.push(
                self.doc
                    .export(ExportMode::updates(&self.emitted))
                    .expect("export updates"),
            );
            self.emitted = current;
        }
    }
    pub fn undo(&mut self) -> bool {
        self.commit();
        self.undo.group_end();
        let changed = self.undo.undo().expect("undo");
        if changed {
            self.revision += 1;
            self.emit();
        }
        self.undo.group_start().expect("undo group");
        changed
    }
    pub fn redo(&mut self) -> bool {
        self.commit();
        self.undo.group_end();
        let changed = self.undo.redo().expect("redo");
        if changed {
            self.revision += 1;
            self.emit();
        }
        self.undo.group_start().expect("undo group");
        changed
    }
    fn flush_history(&self) {
        // Preserve hashes even when callers export before an explicit commit.
        self.doc.commit();
        if !self.pending_hashes.is_empty() {
            for hash in &self.pending_hashes {
                self.doc
                    .get_map("blobs")
                    .insert(hash, true)
                    .expect("blob history");
            }
            self.doc
                .commit_with(CommitOptions::new().origin("blob-history"));
        }
    }
    pub fn export_snapshot(&self) -> Vec<u8> {
        self.flush_history();
        self.doc.export(ExportMode::Snapshot).expect("snapshot")
    }
    pub fn from_snapshot(bytes: &[u8]) -> anyhow::Result<Self> {
        let doc = LoroDoc::new();
        doc.import(bytes)?;
        anyhow::ensure!(
            read::<String>(&doc.get_map("board"), "id").is_some(),
            "missing board id"
        );
        Ok(Self::wrap(doc))
    }
    pub fn import(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        self.commit();
        self.undo.group_end();
        let before = self.doc.oplog_vv();
        let imported = self.doc.import(bytes);
        self.undo.group_start().expect("undo group");
        imported?;
        self.emitted = self.doc.oplog_vv();
        if before != self.emitted {
            self.revision += 1;
        }
        Ok(())
    }
    pub fn version(&self) -> Vec<u8> {
        self.flush_history();
        self.doc.oplog_vv().encode()
    }
    /// Version of a doc with nothing in it (ask a peer for everything).
    pub fn empty_version() -> Vec<u8> {
        VersionVector::default().encode()
    }
    pub fn export_since(&self, version: &[u8]) -> anyhow::Result<Vec<u8>> {
        let vv = VersionVector::decode(version)?;
        self.flush_history();
        Ok(self.doc.export(ExportMode::updates(&vv))?)
    }
    pub fn take_local_updates(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.updates)
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

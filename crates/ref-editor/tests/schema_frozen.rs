//! Schema freeze (web edit spec 6.11): the serialized keys of `Node` and its parts equal the list recorded from
//! commit 85b82c8 (Beta 8). Adding a key fails here.
use loro::{ExportMode, LoroDoc, ToJson};
use ref_editor::{Command, Editor, Group, LineEnd, Node};
use serde_json::{Value, json};
use std::collections::BTreeSet;

// The group reader from released builds. The Loro writer must keep this JSON shape.
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct ReleasedGroup {
    #[serde(default)]
    name: String,
    #[serde(default)]
    parent: Option<String>,
}

#[test]
fn released_group_reader_accepts_filled_snapshots_and_updates() {
    let mut editor = Editor::new("board", "Board").unwrap();
    let original = editor.snapshot().unwrap();
    let version = editor.version();
    let mut group = Group {
        name: "Header".into(),
        parent: Some("root".into()),
        fill: Some("#ff000080".into()),
        locked: true,
    };
    editor
        .execute(Command::PutGroups {
            groups: [("child".into(), group.clone())].into(),
        })
        .unwrap();

    let snapshot = editor.snapshot().unwrap();
    let updates = editor.updates_since(&version).unwrap();
    for (bytes, base) in [(&snapshot, None), (&updates, Some(&original))] {
        let released = LoroDoc::new();
        if let Some(base) = base {
            released.import(base).unwrap();
        }
        released.import(bytes).unwrap();
        let map = released.get_map("studio:groups");
        let value = map.get("child").unwrap().get_deep_value();
        let serialized = value.as_string().unwrap().as_str();
        let group: ReleasedGroup = serde_json::from_str(serialized).unwrap();
        assert_eq!(group.name, "Header");
        assert_eq!(group.parent.as_deref(), Some("root"));
        assert_eq!(
            serde_json::from_str::<Value>(serialized).unwrap(),
            json!({"name": "Header", "parent": "root"})
        );
    }

    let released = LoroDoc::new();
    released.import(&snapshot).unwrap();
    let old_version = released.oplog_vv();
    let legacy_groups = released.get_map("studio:groups");
    let rename = ReleasedGroup {
        name: "Renamed".into(),
        parent: group.parent.clone(),
    };
    legacy_groups
        .insert("child", serde_json::to_string(&rename).unwrap())
        .unwrap();
    released.commit();
    let rename_update = released.export(ExportMode::updates(&old_version)).unwrap();
    let renamed_view = Editor::from_snapshot(&snapshot)
        .unwrap()
        .import_updates(&rename_update)
        .unwrap();
    assert_eq!(renamed_view.groups["child"].name, "Renamed");
    assert_eq!(renamed_view.groups["child"].fill, group.fill);
    assert!(renamed_view.groups["child"].locked, "lock survives a legacy rename");

    group.fill = Some("#0000ff".into());
    editor
        .execute(Command::PutGroups {
            groups: [("child".into(), group.clone())].into(),
        })
        .unwrap();
    let merged = editor.import_updates(&rename_update).unwrap();
    assert_eq!(merged.groups["child"].name, "Renamed");
    assert_eq!(merged.groups["child"].fill, group.fill);

    released.import(&editor.snapshot().unwrap()).unwrap();
    legacy_groups.delete("child").unwrap();
    released.commit();
    assert!(
        editor
            .merge(&released.export(ExportMode::Snapshot).unwrap())
            .unwrap()
            .groups
            .is_empty()
    );
    assert!(released.get_map("studio:groupFills").get("child").is_some());

    // A legacy undo restores only the group record and makes the orphan visible again.
    legacy_groups
        .insert("child", serde_json::to_string(&rename).unwrap())
        .unwrap();
    released.commit();
    let restored = editor
        .merge(&released.export(ExportMode::Snapshot).unwrap())
        .unwrap();
    assert_eq!(restored.groups["child"].fill, group.fill);
}

const RULE: &str = "Schema rule (web edit design, 6.11): a new document \
field ships in a desktop release first; the web build that writes it comes one release later. If you meant to \
add or remove this key, ship it on desktop first, then update the frozen list in this test in the release that \
lets web write it.";

/// Keys of `Node` as of Beta 8 (85b82c8).
const NODE: &[&str] = &[
    "id", "kind", "x", "y", "width", "height", "rotation", "opacity", "z", "locked", "name", "fill", "stroke",
    "strokeWidth", "text", "fontSize", "points", "asset", "url", "comment", "crop", "flipX", "flipY", "grayscale",
    "textColor", "textFormat", "group", "startBinding", "endBinding", "textScale", "textBox", "compact",
    "freeRatio", "nearest", "showLabel", "rounded", "shadow", "table", "sticker", "hidden", "startHead", "endHead",
    "keepScreenSize",
];
const TEXT_FORMAT: &[&str] = &["runs", "paras", "padding"];
const TEXT_RUN: &[&str] = &[
    "len", "size", "color", "bold", "italic", "underline", "strike", "font", "weight", "spacing", "highlight",
];
const TEXT_PARA: &[&str] = &["align", "top", "bottom", "indent", "lineHeight"];
const TABLE: &[&str] = &["columns", "heights", "rows", "headerRow", "headerCol"];
const CELL: &[&str] = &["text", "fill"];

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object().expect("object").keys().cloned().collect()
}

fn check(part: &str, v: &Value, frozen: &[&str]) {
    let now = keys(v);
    let then: BTreeSet<String> = frozen.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        now, then,
        "serialized keys of {part} changed (added: {:?}, removed: {:?}).\n{RULE}",
        now.difference(&then).collect::<Vec<_>>(),
        then.difference(&now).collect::<Vec<_>>()
    );
}

#[test]
fn node_and_parts_keep_the_beta8_keys() {
    let mut node: Node = serde_json::from_value(json!({
        "id": "k", "kind": "rectangle", "x": 0, "y": 0, "width": 1, "height": 1, "rotation": 0, "opacity": 1,
        "z": 0, "locked": false, "name": "", "fill": "", "stroke": "", "strokeWidth": 0, "text": "",
        "fontSize": 1, "points": [], "asset": null, "url": null, "comment": "",
        "textFormat": {
            "runs": [{"len": 1, "size": 1, "color": "", "bold": false, "italic": false, "underline": false,
                      "strike": false, "font": "", "weight": 400, "spacing": 0, "highlight": null}],
            "paras": [{"align": 0, "top": 0, "bottom": 0, "indent": 0, "lineHeight": 1}],
            "padding": [0, 0]
        },
        "table": {"columns": [1], "heights": [1], "rows": [[{"text": "", "fill": null}]]}
    }))
    .unwrap_or_else(|e| panic!("a default Node no longer deserializes from the Beta 8 shape: {e}\n{RULE}"));
    // Keys left out while unset (skip_serializing_if) only show when set.
    (node.start_head, node.end_head, node.keep_screen_size) = (Some(LineEnd::None), Some(LineEnd::None), true);
    // `parentId` is skipped while unset and never stored in the item map (see `item_parent_is_not_stored_on_the_item`).
    assert!(serde_json::to_value(&node).unwrap().get("parentId").is_none());
    let v = serde_json::to_value(&node).unwrap();
    check("Node", &v, NODE);
    check("TextFormat", &v["textFormat"], TEXT_FORMAT);
    check("TextRun", &v["textFormat"]["runs"][0], TEXT_RUN);
    check("TextPara", &v["textFormat"]["paras"][0], TEXT_PARA);
    check("Table", &v["table"], TABLE);
    check("Cell", &v["table"]["rows"][0][0], CELL);
}

#[test]
fn item_parent_is_not_stored_on_the_item() {
    let mut editor = Editor::new("board", "Board").unwrap();
    let base = json!({"kind": "rectangle", "x": 0, "y": 0, "width": 1, "height": 1, "rotation": 0, "opacity": 1,
        "z": 0, "locked": false, "name": "", "fill": "#ffffff", "stroke": "#000000", "strokeWidth": 0, "text": "",
        "fontSize": 1, "points": [], "asset": null, "url": null, "comment": ""});
    let mut parent = base.clone();
    parent["id"] = json!("p");
    let mut child = base;
    child["id"] = json!("c");
    child["parentId"] = json!("p");
    let items: Vec<Node> = vec![serde_json::from_value(parent).unwrap(), serde_json::from_value(child).unwrap()];
    editor.execute(Command::Put { items }).unwrap();
    let released = LoroDoc::new();
    released.import(&editor.snapshot().unwrap()).unwrap();
    let stored = released.get_map("studio:item:c").get_deep_value().to_json_value();
    let stored_keys: BTreeSet<String> = keys(&stored);
    let frozen: BTreeSet<String> = NODE.iter().map(|s| s.to_string()).collect();
    assert!(stored_keys.is_subset(&frozen), "stored item keys beyond Beta 8: {:?}", stored_keys.difference(&frozen));
}

//! Schema freeze (web edit spec 6.11): the serialized keys of `Node` and its parts equal the list recorded from
//! commit 85b82c8 (Beta 8). Adding a key fails here.
use ref_editor::{LineEnd, Node};
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
    let v = serde_json::to_value(&node).unwrap();
    check("Node", &v, NODE);
    check("TextFormat", &v["textFormat"], TEXT_FORMAT);
    check("TextRun", &v["textFormat"]["runs"][0], TEXT_RUN);
    check("TextPara", &v["textFormat"]["paras"][0], TEXT_PARA);
    check("Table", &v["table"], TABLE);
    check("Cell", &v["table"]["rows"][0][0], CELL);
}

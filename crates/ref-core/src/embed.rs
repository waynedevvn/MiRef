//! A board inside another app's page: open plain items, insert more, read them back as items and as SVG.
//!
//! The page owns the document (storage, versions, access). Items travel as `ref_editor::Node` JSON where every field at
//! its default may be left out, so the page can keep and write them compactly.
use crate::doc::Board;
use crate::library::Asset;
use crate::{Core, Effect, Event};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ref_editor::{Command, Group, Node};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAX_ITEMS: usize = 10_000;

#[derive(serde::Deserialize)]
struct Payload {
    #[serde(default)]
    items: Vec<Map<String, Value>>,
    #[serde(default)]
    groups: BTreeMap<String, Group>,
    #[serde(default)]
    assets: BTreeMap<String, Asset>,
    /// Bytes of the images, base64 by content hash.
    #[serde(default)]
    originals: BTreeMap<String, String>,
}

fn template() -> Map<String, Value> {
    let Value::Object(map) = json!({
        "id": "", "kind": "rectangle", "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0, "rotation": 0.0, "opacity": 1.0,
        "z": 0.0, "locked": false, "name": "", "fill": "transparent", "stroke": "transparent", "strokeWidth": 0.0, "text": "",
        "fontSize": 22.0, "points": [], "asset": null, "url": null, "comment": ""
    }) else { unreachable!() };
    map
}

fn node(fields: Map<String, Value>) -> Result<Node> {
    let mut full = template();
    full.extend(fields);
    Ok(serde_json::from_value(Value::Object(full))?)
}

/// The item without the fields that say nothing.
fn compact(item: &Node) -> Result<Map<String, Value>> {
    let Value::Object(all) = serde_json::to_value(item)? else { unreachable!() };
    let defaults: Map<String, Value> = match serde_json::to_value(node(Map::new())?)? { Value::Object(map) => map, _ => unreachable!() };
    Ok(all.into_iter().filter(|(key, value)| matches!(key.as_str(), "id" | "kind") || defaults.get(key) != Some(value)).collect())
}

fn read(payload: &str) -> Result<(Vec<Node>, Payload)> {
    let mut payload: Payload = serde_json::from_str(payload)?;
    ensure!(payload.items.len() <= MAX_ITEMS, "Too many items");
    let items = std::mem::take(&mut payload.items).into_iter().map(node).collect::<Result<_>>()?;
    Ok((items, payload))
}

/// A picture's pixels, upright.
pub fn decode(bytes: &[u8]) -> Option<image::DynamicImage> {
    ref_pur::probe::decode_upright(bytes).ok()
}

/// Replace the open board. The device keeps no copy of it: the page saves.
pub fn open(core: &mut Core, payload: &str) -> Result<Vec<Effect>> {
    let (items, payload) = read(payload)?;
    let board = Board::from_bundle("Board", items.clone(), payload.groups, 1)?;
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(Event::Open(board), &state);
    for (hash, encoded) in &payload.originals {
        let bytes = STANDARD.decode(encoded)?;
        ensure!(blake3::hash(&bytes).to_hex().as_str() == hash, "Image does not match its hash");
        crate::library::publish_blob(core, core.board_id.as_deref(), hash, &bytes)?;
    }
    crate::library::import_pasted_assets(core, &items, &payload.assets, None)?;
    effects.push(Effect::View);
    Ok(effects)
}

/// Where inserted items get their centre.
pub enum Place {
    /// The middle of the view.
    View,
    /// A point of the canvas in CSS pixels.
    Screen([f64; 2]),
    /// A point of the board.
    World([f64; 2]),
}

/// Insert items, selected, as one undo step.
pub fn insert(core: &mut Core, payload: &str, place: Place) -> Result<Vec<Effect>> {
    let (items, payload) = read(payload)?;
    ensure!(!items.is_empty(), "Nothing to insert");
    core.paste_at = Some(match place {
        Place::View => core.camera().to_world(core.viewport_center()),
        Place::Screen(at) => core.camera().to_world(at),
        Place::World(at) => at,
    });
    let bundle = json!({ "items": items, "groups": payload.groups, "assets": payload.assets, "originals": payload.originals });
    refused(crate::ops::paste(core, &format!("{}{bundle}", crate::ops::CLIPBOARD_ITEMS_PREFIX)))
}

/// The page hears why a change was refused instead of a toast nobody asked for.
fn refused(effects: Vec<Effect>) -> Result<Vec<Effect>> {
    if let Some(Effect::Error(message)) = effects.iter().find(|e| matches!(e, Effect::Error(_))) {
        anyhow::bail!("{message}");
    }
    Ok(effects)
}

#[derive(serde::Deserialize)]
struct Change {
    id: String,
    #[serde(default)]
    fields: Map<String, Value>,
    #[serde(default)]
    delete: bool,
    /// A new item with these fields.
    #[serde(default)]
    add: bool,
    /// The record of the group with this id instead of an item (new items may name it).
    #[serde(default)]
    group: Option<Group>,
}

/// Change, add and delete items as one undo step.
pub fn patch(core: &mut Core, changes: &str) -> Result<Vec<Effect>> {
    let mut changes: Vec<Change> = serde_json::from_str(changes)?;
    let groups: BTreeMap<String, Group> = changes.iter_mut().filter_map(|c| Some((c.id.clone(), c.group.take()?))).collect();
    changes.retain(|c| !groups.contains_key(&c.id));
    let board = core.board.as_ref().context("No board is open")?;
    let (gone, kept): (Vec<Change>, Vec<Change>) = changes.into_iter().filter(|c| board.get(&c.id).is_some() != c.add).partition(|c| c.delete);
    let mut items = Vec::with_capacity(kept.len());
    for mut change in kept {
        if change.add {
            change.fields.insert("id".into(), Value::String(change.id));
            items.push(node(change.fields)?);
            continue;
        }
        let Value::Object(mut full) = serde_json::to_value(board.get(&change.id).context("Unknown item")?)? else { unreachable!() };
        full.extend(change.fields);
        full.insert("id".into(), Value::String(change.id));
        items.push(serde_json::from_value::<Node>(Value::Object(full))?);
    }
    let mut effects = Vec::new();
    let began = core.board.as_mut().is_some_and(|b| b.begin_group().is_ok());
    if !groups.is_empty() {
        effects.extend(core.commit_board(Command::PutGroups { groups }));
    }
    if !items.is_empty() {
        effects.extend(core.commit_board(Command::Put { items }));
    }
    if !gone.is_empty() {
        effects.extend(core.commit_board(Command::Delete { ids: gone.into_iter().map(|c| c.id).collect() }));
    }
    if began && let Some(board) = core.board.as_mut() {
        board.end_group();
    }
    refused(effects)
}

/// Counts up with every change of the board.
pub fn revision(core: &Core) -> u64 {
    core.board().map_or(0, |b| b.revision().1)
}

/// `{items, groups, assets, svg}`: the items bottom to top, their groups, and each visible item drawn as an SVG `<g>`.
/// Images are drawn with `href="asset:<hash>"`; the page puts its own bytes there.
pub fn export(core: &Core) -> String {
    let Some(board) = core.board() else { return "{\"items\":[],\"groups\":{},\"svg\":{}}".into() };
    let mut items: Vec<Node> = board.items().into_iter().cloned().collect();
    items.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    let items = crate::export::resolve_connectors(&items);
    let svg: BTreeMap<&str, String> = items.iter().filter(|it| !it.hidden)
        .map(|it| (it.id.as_str(), crate::export::svg_item::svg_node_fitted(it, it.asset.as_ref().map(|h| format!("asset:{h}")).as_deref(), true)))
        .collect();
    let used: BTreeMap<_, _> = board.groups().iter().filter(|(id, _)| {
        items.iter().any(|it| it.group.as_ref() == Some(id)) || board.groups().values().any(|g| g.parent.as_ref() == Some(id))
    }).collect();
    let assets: BTreeMap<_, _> = core.library.assets.iter()
        .filter(|(hash, _)| items.iter().any(|it| it.asset.as_ref() == Some(hash))).collect();
    json!({
        "assets": assets,
        "items": items.iter().filter_map(|it| compact(it).ok()).collect::<Vec<_>>(),
        "groups": used,
        "svg": svg,
    }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(payload: &str) -> Core {
        let (mut core, _, _) = crate::library::tests::setup();
        open(&mut core, payload).unwrap();
        core
    }

    #[test]
    fn items_come_back_compact_with_their_groups_and_drawing() {
        let mut core = opened(r##"{"items":[
            {"id":"a","kind":"rectangle","x":10,"y":20,"width":100,"height":40,"fill":"#ffffff","text":"SPIN","group":"g","name":"spin"},
            {"id":"b","kind":"ellipse","x":0,"y":0,"width":20,"height":20,"stroke":"#000000","strokeWidth":2,"z":1,"group":"g"}],
            "groups":{"g":{"name":"spin"}}}"##);
        let out: Value = serde_json::from_str(&export(&core)).unwrap();
        assert_eq!(out["groups"]["g"]["name"], "spin");
        assert_eq!(out["items"][0]["text"], "SPIN");
        assert!(out["items"][0].get("locked").is_none(), "defaults are left out");
        assert!(out["svg"]["a"].as_str().unwrap().contains(">SPIN</text>") && out["svg"]["a"].as_str().unwrap().contains("textLength"));
        // what came out opens again
        let again = opened(&export(&core));
        assert_eq!(again.board().unwrap().items().len(), 2);
        let before = revision(&core);
        insert(&mut core, r##"{"items":[{"id":"x","kind":"rectangle","width":50,"height":50}]}"##, Place::World([200., 200.])).unwrap();
        assert_eq!(core.board().unwrap().items().len(), 3);
        assert_eq!(core.selection().len(), 1);
        assert!(revision(&core) > before);
    }

    #[test]
    fn a_patch_is_one_undo_step() {
        let mut core = opened(r##"{"items":[{"id":"a","kind":"rectangle","width":10,"height":10},{"id":"b","kind":"rectangle","width":10,"height":10}]}"##);
        patch(&mut core, r##"[{"id":"a","fields":{"x":50,"text":"Hi"}},{"id":"b","delete":true},{"id":"nope","delete":true}]"##).unwrap();
        assert_eq!(core.board().unwrap().items().len(), 1);
        assert_eq!(core.board().unwrap().get("a").unwrap().x, 50.);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().items().len(), 2);
        assert_eq!(core.board().unwrap().get("a").unwrap().x, 0.);
        // a new item comes in with the same step; one that is there already is not added again
        patch(&mut core, r##"[{"id":"g","group":{"name":"home"}},{"id":"n","add":true,"fields":{"kind":"rectangle","width":5,"height":5,"group":"g"}},{"id":"b","add":true,"fields":{"kind":"text"}},{"id":"a","delete":true}]"##).unwrap();
        assert_eq!(core.board().unwrap().items().len(), 2);
        assert_eq!(serde_json::from_str::<Value>(&export(&core)).unwrap()["groups"]["g"]["name"], "home");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert!(core.board().unwrap().get("n").is_none() && core.board().unwrap().get("a").is_some());
    }

    #[test]
    fn a_dropped_picture_is_in_what_the_page_reads() {
        let mut core = opened(r##"{"items":[{"id":"a","kind":"rectangle","width":10,"height":10}]}"##);
        core.set_capabilities(crate::caps::Capabilities::embed_editor());
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(30, 20, image::Rgba([200, 20, 20, 255]))
            .write_with_encoder(image::codecs::png::PngEncoder::new(&mut png)).unwrap();
        let state = core.ui_state(false, false);
        core.dispatch(Event::File { purpose: "drop".into(), name: "reel.png".into(), bytes: png }, &state);
        let out: Value = serde_json::from_str(&export(&core)).unwrap();
        let hash = out["items"].as_array().unwrap().iter().find_map(|i| i["asset"].as_str()).expect("the picture is an item");
        assert_eq!((&out["assets"][hash]["mime"], &out["assets"][hash]["width"]), (&json!("image/png"), &json!(30.0)));
    }

    #[test]
    fn a_shape_turns_into_another_and_keeps_its_words() {
        let mut core = opened(r##"{"items":[{"id":"a","kind":"ellipse","width":80,"height":80,"fill":"#dcfce7","text":"SPIN"}]}"##);
        core.set_capabilities(crate::caps::Capabilities::embed_editor());
        core.selection = vec!["a".into()];
        for (key, shape) in [("star", "star"), ("rounded-rect", "rounded-rect"), ("rectangle", "rectangle"), ("ellipse", "ellipse")] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(crate::ui::Panel::Selection, format!("sel:shape-kind:{key}"), crate::ui::Value::Click), &state);
            let out: Value = serde_json::from_str(&export(&core)).unwrap();
            assert_eq!((&out["items"][0]["shape"], &out["items"][0]["text"]), (&json!(shape), &json!("SPIN")));
        }
    }
}

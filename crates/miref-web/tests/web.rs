//! Browser acceptance tests for `miref-web` (`wasm-pack test --headless --chrome crates/miref-web`).
#![cfg(target_arch = "wasm32")]

use js_sys::{Array, Function, Map, Object, Reflect, Uint8Array};
use miref_web::App;
use ref_core::access::{AccessBody, Guest, Member, Role, SignedAccess};
use ref_core::doc::Board;
use ref_core::fixtures;
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen_test::*;

wasm_bindgen_test_configure!(run_in_browser);

struct JsMockHost {
    host: JsValue,
    writes: Rc<RefCell<Vec<(String, Option<Vec<u8>>)>>>,
    _closures: Vec<JsValue>,
}

fn make_mock_host(blobs: Vec<(String, String)>) -> JsMockHost {
    let writes: Rc<RefCell<Vec<(String, Option<Vec<u8>>)>>> = Rc::new(RefCell::new(Vec::new()));
    let blob_set = Rc::new(RefCell::new(blobs));
    let obj = Object::new();
    let mut closures: Vec<JsValue> = Vec::new();

    let now_cb = Closure::wrap(Box::new(|| 1_700_000_000_000.0_f64) as Box<dyn FnMut() -> f64>);
    Reflect::set(&obj, &"now".into(), now_cb.as_ref()).unwrap();
    closures.push(now_cb.into_js_value());

    let writes_c = writes.clone();
    let write_cb = Closure::wrap(Box::new(move |name: String, val: JsValue| {
        let data = if val.is_null() || val.is_undefined() {
            None
        } else {
            val.dyn_into::<Uint8Array>().ok().map(|a| a.to_vec())
        };
        writes_c.borrow_mut().push((name, data));
    }) as Box<dyn FnMut(String, JsValue)>);
    Reflect::set(&obj, &"storeWrite".into(), write_cb.as_ref()).unwrap();
    closures.push(write_cb.into_js_value());

    let blobs_c = blob_set.clone();
    let has_cb = Closure::wrap(Box::new(move |board: String, hash: String| {
        blobs_c.borrow().iter().any(|(b, h)| b == &board && h == &hash)
    }) as Box<dyn FnMut(String, String) -> bool>);
    Reflect::set(&obj, &"blobHas".into(), has_cb.as_ref()).unwrap();
    closures.push(has_cb.into_js_value());

    let open_cb = Closure::wrap(Box::new(|_b: String, _h: String, _t: f64| 1.0_f64) as Box<dyn FnMut(String, String, f64) -> f64>);
    Reflect::set(&obj, &"blobOpen".into(), open_cb.as_ref()).unwrap();
    closures.push(open_cb.into_js_value());

    let bw_cb = Closure::wrap(Box::new(|_s: f64, _c: JsValue| {}) as Box<dyn FnMut(f64, JsValue)>);
    Reflect::set(&obj, &"blobWrite".into(), bw_cb.as_ref()).unwrap();
    closures.push(bw_cb.into_js_value());

    let bc_cb = Closure::wrap(Box::new(|_s: f64, _ok: bool| {}) as Box<dyn FnMut(f64, bool)>);
    Reflect::set(&obj, &"blobClose".into(), bc_cb.as_ref()).unwrap();
    closures.push(bc_cb.into_js_value());

    let wake_cb = Closure::wrap(Box::new(|| {}) as Box<dyn FnMut()>);
    Reflect::set(&obj, &"wake".into(), wake_cb.as_ref()).unwrap();
    closures.push(wake_cb.into_js_value());

    JsMockHost { host: obj.into(), writes, _closures: closures }
}

fn make_options(node_key: &[u8; 32], files: Vec<(String, Vec<u8>)>) -> JsValue {
    let opts = Object::new();
    Reflect::set(&opts, &"nodeKey".into(), &Uint8Array::from(node_key.as_slice())).unwrap();
    let map = Map::new();
    for (k, v) in files {
        map.set(&JsValue::from_str(&k), &Uint8Array::from(v.as_slice()));
    }
    Reflect::set(&opts, &"files".into(), &map).unwrap();
    let locales = Array::new();
    locales.push(&JsValue::from_str("en-US"));
    Reflect::set(&opts, &"locales".into(), &locales).unwrap();
    Reflect::set(&opts, &"platform".into(), &JsValue::from_str("mac")).unwrap();
    Reflect::set(&opts, &"touch".into(), &JsValue::from_bool(false)).unwrap();
    opts.into()
}

fn seed_admitted_board(
    board_id: &str,
    owner_key: &[u8; 32],
    viewer_key: &[u8; 32],
    items: Vec<ref_editor::Node>,
) -> (Vec<(String, Vec<u8>)>, String) {
    seed_board_with_role(board_id, owner_key, viewer_key, items, Role::Viewer)
}

fn seed_board_with_role(
    board_id: &str,
    owner_key: &[u8; 32],
    viewer_key: &[u8; 32],
    items: Vec<ref_editor::Node>,
    role: Role,
) -> (Vec<(String, Vec<u8>)>, String) {
    let owner_node = ref_sync::node_id_from_key(owner_key);
    let viewer_node = ref_sync::node_id_from_key(viewer_key);

    let board = Board::from_items("Web Fixture", items, 1).unwrap();
    let doc_bytes = board.snapshot().unwrap();

    let body = AccessBody {
        board: board_id.to_owned(),
        owner_node: owner_node.clone(),
        rev: 1,
        members: vec![Member {
            email: "owner@example.com".into(),
            name: "Owner".into(),
            role: Role::Owner,
            nodes: vec![owner_node.clone()],
            picture: String::new(),
            expires_ms: None,
            sub: String::new(),
        }],
        signer: owner_node.clone(),
        recovery: vec![],
        pending_owner: String::new(),
        links: vec![],
        guests: vec![Guest {
            node: viewer_node.clone(),
            name: "Web Guest".into(),
            role,
            link: "l1".into(),
            expires_ms: None,
        }],
        domains: vec![],
        at_ms: None,
    };
    let mut sign_msg = b"miref-board-access-v1\0".to_vec();
    sign_msg.extend(serde_json::to_vec(&body).unwrap());
    let signature = ref_sync::sign_with_key(owner_key, &sign_msg);
    let signed = SignedAccess { body, signature };

    let mut pin_msg = b"miref-owner-pin-v1\0".to_vec();
    pin_msg.extend(board_id.as_bytes());
    pin_msg.push(0);
    pin_msg.extend(owner_node.as_bytes());
    let pin_sig = ref_sync::sign_with_key(viewer_key, &pin_msg);
    let pin_json = serde_json::json!({
        "board": board_id,
        "ownerNode": owner_node,
        "signature": pin_sig,
    });

    let files = vec![
        (format!("boards/{board_id}/doc.loro"), doc_bytes),
        (format!("access/{board_id}.json"), serde_json::to_vec(&signed).unwrap()),
        (format!("access/{board_id}.pin.json"), serde_json::to_vec(&pin_json).unwrap()),
    ];
    let link = format!("https://miref.e18.us/b/{board_id}#t={owner_node}");
    (files, link)
}

fn world_transform(frame: &ref_canvas::protocol::Frame) -> Option<[f64; 6]> {
    frame.ops.iter().find_map(|op| match op {
        ref_canvas::protocol::Op::Node(n) if n.id == ref_scene::board::WORLD => Some(n.transform.0),
        _ => None,
    })
}

#[wasm_bindgen_test]
fn acceptance_a_bad_link_gives_error_toast() {
    let mock = make_mock_host(vec![]);
    let opts = make_options(&[3u8; 32], vec![]);
    let app = App::new(mock.host.clone(), opts).expect("App::new");
    app.open_link("https://invalid.example/not-miref", "Ada");

    let toasts = app.panel("toasts");
    let text = toasts.as_string().expect("panel('toasts') must return JSON string");
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
    assert!(
        text.contains("error") || parsed.to_string().contains("not a miref board link"),
        "expected error toast in toasts panel, got: {text}"
    );
}

#[wasm_bindgen_test]
fn acceptance_b_c_d_f_fixture_frames_panels_pan_and_store_write() {
    let owner_key = [10u8; 32];
    let viewer_key = [20u8; 32];
    let items = fixtures::board_items();
    let expected_items = items.len();
    let (files, link) = seed_admitted_board("fixture_web", &owner_key, &viewer_key, items);

    let mock = make_mock_host(vec![]);
    let opts = make_options(&viewer_key, files);
    let app = App::new(mock.host.clone(), opts).expect("App::new");
    app.set_viewport(1280.0, 800.0, 2.0, None, None, None, None);
    app.open_link(&link, "Ada");

    // (b) takeFrames returns valid protocol frames with expected node count.
    let frames = app.take_frames();
    assert!(frames.length() > 0, "expected frames from takeFrames()");
    let last_bytes = frames
        .get(frames.length() - 1)
        .dyn_into::<Uint8Array>()
        .expect("Uint8Array frame")
        .to_vec();
    let decoded = ref_canvas::protocol::decode(&last_bytes).expect("ref_canvas::protocol::decode");
    let item_roots = decoded
        .ops
        .iter()
        .filter(|op| matches!(op, ref_canvas::protocol::Op::Node(n) if n.parent == ref_scene::board::WORLD))
        .count();
    assert_eq!(item_roots, expected_items, "fixture node count mismatch");
    let before_world = world_transform(&decoded).expect("WORLD transform before drag");

    // (c) every step-1 panel name returns JSON or null without panic.
    let step1_panels = [
        "topBar", "camera", "pages", "minimap", "toasts", "share", "slideshow", "player", "empty",
    ];
    for name in step1_panels {
        let val = app.panel(name);
        if !val.is_null() {
            let s = val.as_string().expect("non-null panel must be string");
            let _: serde_json::Value = serde_json::from_str(&s).expect("valid panel JSON");
        }
    }
    assert!(app.panel("nonexistentPanel").is_null());

    // (d) pointer drag on empty canvas yields a view frame with a moved world transform.
    app.pointer("down", 1, 12.0, 12.0, 0, 0, "mouse", 1, 0.0);
    app.pointer("move", 1, 132.0, 72.0, 0, 0, "mouse", 1, 0.0);
    app.pointer("up", 1, 132.0, 72.0, 0, 0, "mouse", 1, 0.0);
    let drag_frames = app.take_frames();
    assert!(drag_frames.length() > 0, "pointer drag must emit view frame");
    let after_bytes = drag_frames
        .get(drag_frames.length() - 1)
        .dyn_into::<Uint8Array>()
        .expect("Uint8Array frame")
        .to_vec();
    let after_decoded = ref_canvas::protocol::decode(&after_bytes).expect("decode drag frame");
    let after_world = world_transform(&after_decoded).expect("WORLD transform after drag");
    assert!(
        (after_world[4] - before_world[4]).abs() > 10.0 || (after_world[5] - before_world[5]).abs() > 10.0,
        "world transform did not move: before={before_world:?}, after={after_world:?}"
    );

    // (f) store writes reached Host.storeWrite.
    assert!(
        mock.writes.borrow().iter().any(|(name, bytes)| name == "studio-sync.json" && bytes.is_some()),
        "expected studio-sync.json write to reach Host.storeWrite"
    );

    // Verify ui() decoding with null, doubleClick, boolean, string, number, [x,y] never panics.
    app.ui("camera", "camera:zoom-in", JsValue::NULL);
    let dbl = Object::new();
    Reflect::set(&dbl, &"type".into(), &"doubleClick".into()).unwrap();
    app.ui("topBar", "topbar:title", dbl.into());
    app.ui("topBar", "topbar:title", JsValue::from_bool(true));
    app.ui("topBar", "topbar:title", JsValue::from_str("Ignored"));
    app.ui("camera", "camera:zoom", JsValue::from_f64(1.0));
    let pt = Array::new();
    pt.push(&JsValue::from_f64(0.5));
    pt.push(&JsValue::from_f64(0.5));
    app.ui("minimap", "minimap:canvas", pt.into());

    // themeCss, lodSide, status, tick, takeEffects (title), pinch, key, blobReady, start()
    let css = app.theme_css();
    assert!(css.contains("--graphite-void:"));
    assert!(css.contains("--accent:"));
    assert_eq!(app.lod_side(800.0, 600.0, 0.2, 0, 2.0, 800), 512);
    let status = app.status();
    assert!(Reflect::get(&status, &"state".into()).unwrap().as_string().is_some());
    let effects = app.take_effects();
    let has_title = (0..effects.length()).any(|i| {
        let e = effects.get(i);
        Reflect::get(&e, &"kind".into()).ok().and_then(|v| v.as_string()).as_deref() == Some("title")
            && Reflect::get(&e, &"text".into()).ok().and_then(|v| v.as_string()).as_deref() == Some("Web Fixture")
    });
    assert!(has_title, "expected Title shell effect for opened board");
    app.pinch(640.0, 400.0, 1.5, 20.0, -15.0);
    assert!(app.take_frames().length() > 0, "pinch must emit view frame");
    let _ = app.key("0", "Digit0", 0, true);
    app.blob_ready("fixture_web", &"a".repeat(64));
    app.tick(1_700_000_001_000.0);

    // Top-level `start(host, options)` factory works identically to `new App(host, options)`.
    let started = miref_web::start(mock.host.clone(), make_options(&viewer_key, vec![])).expect("start()");
    assert!(started.theme_css().contains("--graphite-void:"));
}

#[wasm_bindgen_test]
fn acceptance_e_raster_text_returns_non_empty_mask() {
    let mock = make_mock_host(vec![]);
    let opts = make_options(&[4u8; 32], vec![]);
    let app = App::new(mock.host.clone(), opts).expect("App::new");

    let mask = app.raster_text("Aa", "Open Sans", 24.0, 400.0, false, 0.0, 2.0, None, None);
    assert_eq!(Reflect::get(&mask, &"rgba".into()).unwrap().as_bool(), Some(false));
    let width = Reflect::get(&mask, &"width".into()).unwrap().as_f64().unwrap() as u32;
    let height = Reflect::get(&mask, &"height".into()).unwrap().as_f64().unwrap() as u32;
    let data = Reflect::get(&mask, &"data".into())
        .unwrap()
        .dyn_into::<Uint8Array>()
        .expect("mask.data must be Uint8Array");
    assert!(width > 0 && height > 0);
    assert_eq!(data.length(), width * height);
    assert!(data.to_vec().iter().any(|&v| v > 0));
}

#[wasm_bindgen_test]
fn glyph_bridge_returns_run_vertices_uploads_once_and_pending_on_zero_budget() {
    let (app, _host) = edit_app("glyph_sharp", vec![], Role::Editor);
    assert!(app.sharp_text(), "sharpText is on by default");
    app.ui("settings", "setting:sharpText", JsValue::from_bool(false));
    assert!(!app.sharp_text(), "sharpText turns off");
    app.ui("settings", "setting:sharpText", JsValue::from_bool(true));
    assert!(app.sharp_text(), "sharpText turns back on");

    app.glyph_reset();
    app.glyph_frame(0.0, Some(2));
    let cold = app.glyph_run(7, 0, "Ab", "Open Sans", 24.0, 400.0, false, 0.0, 10.0, 20.0, 0xff00_00ff, Some(24.0));
    let pending = Reflect::get(&cold, &"pending".into()).unwrap().as_bool().unwrap();
    assert!(pending, "a zero budget leaves glyphs out");

    app.glyph_frame(5000.0, None);
    let run = app.glyph_run(7, 0, "Ab", "Open Sans", 24.0, 400.0, false, 0.0, 10.0, 20.0, 0xff00_00ff, Some(24.0));
    let verts = Reflect::get(&run, &"verts".into()).unwrap().dyn_into::<js_sys::Float32Array>().unwrap();
    assert_eq!(verts.length(), 2 * 6 * 9, "6 vertices of 9 floats per glyph");
    let first = verts.to_vec();
    assert_eq!((first[5], first[8]), (1.0, 1.0), "opaque red, premultiplied");
    assert!(app.glyph_uploads().length() > 0);
    assert_eq!(app.glyph_uploads().length(), 0, "uploads drain once");
    app.glyph_drop_node(7);
}

#[wasm_bindgen_test]
fn glyph_bridge_tags_bitmap_quads_and_uploads() {
    let (app, _host) = edit_app("glyph_color", vec![], Role::Editor);
    app.add_font(include_bytes!("../../ref-text/tests/fixtures/emoji/cbdt.ttc"));
    app.glyph_reset();
    app.glyph_frame(5000.0, None);
    let run = app.glyph_run(
        7, 0, "A❤\u{fe0f}A", "MiRef CBDT Text", 16.0, 400.0, false, 0.0, 0.0, 20.0,
        0xff00_0080, Some(16.0),
    );
    let kinds = Reflect::get(&run, &"kinds".into()).unwrap().dyn_into::<Uint8Array>().unwrap();
    assert_eq!(kinds.to_vec(), [0, 1, 0]);
    let verts = Reflect::get(&run, &"verts".into()).unwrap().dyn_into::<js_sys::Float32Array>().unwrap().to_vec();
    let alpha = 128.0 / 255.0;
    assert_eq!(verts[5..9], [alpha, 0., 0., alpha]);
    assert_eq!(verts[54 + 5..54 + 9], [alpha; 4]);

    let uploads = app.glyph_uploads();
    let mut uploads = uploads.iter();
    for kind in [0., 1.] {
        let upload = uploads.next().expect("one upload per kind");
        assert_eq!(Reflect::get(&upload, &"kind".into()).unwrap().as_f64(), Some(kind));
        assert_eq!(Reflect::get(&upload, &"page".into()).unwrap().as_f64(), Some(0.));
    }
    assert!(uploads.next().is_none());
    app.glyph_reset();
}

#[wasm_bindgen_test]
fn raster_bridge_tags_mixed_runs_and_bakes_rgb_without_run_alpha() {
    let (app, _host) = edit_app("raster_color", vec![], Role::Editor);
    app.add_font(include_bytes!("../../ref-text/tests/fixtures/emoji/cbdt.ttc"));
    let run = app.raster_text(
        "A❤\u{fe0f}", "MiRef CBDT Text", 16.0, 400.0, false, -7.0, 1.0, Some(0x283c_5080), None,
    );
    let prop = |name: &str| Reflect::get(&run, &name.into()).unwrap();
    assert_eq!(prop("rgba").as_bool(), Some(true));
    let (left, top, width, height) = (
        prop("left").as_f64().unwrap() as i32,
        prop("top").as_f64().unwrap() as i32,
        prop("width").as_f64().unwrap() as i32,
        prop("height").as_f64().unwrap() as i32,
    );
    let data = prop("data").dyn_into::<Uint8Array>().unwrap().to_vec();
    assert_eq!(data.len(), (width * height * 4) as usize);
    let pixel = |x, y| {
        let index = (((y - top) * width + x - left) * 4) as usize;
        &data[index..index + 4]
    };
    assert_eq!(pixel(2, -3), [40, 60, 80, 255]);
    assert_eq!(pixel(3, -3), [255, 0, 0, 255]);
}

#[wasm_bindgen_test]
fn malformed_js_inputs_never_panic() {
    let mock = make_mock_host(vec![]);
    let opts = make_options(&[5u8; 32], vec![]);
    let app = App::new(mock.host.clone(), opts).expect("App::new");

    // Bad key length fails cleanly with Err, never panics.
    let bad_opts = Object::new();
    Reflect::set(&bad_opts, &"nodeKey".into(), &Uint8Array::new_with_length(5)).unwrap();
    assert!(App::new(mock.host.clone(), bad_opts.into()).is_err());
    assert!(App::new(JsValue::NULL, make_options(&[5u8; 32], vec![])).is_err());

    // NaN / unknown inputs are safely ignored.
    app.set_viewport(f64::NAN, -10.0, 0.0, None, None, None, None);
    app.pointer("bogus", 0, f64::NAN, f64::INFINITY, 99, 0, "touch", 0, 0.0);
    app.wheel(f64::NAN, 0.0, 1.0, 1.0, 0, None);
    app.pinch(0.0, 0.0, f64::NAN, f64::INFINITY, 0.0);
    app.ui("unknownPanel", "x", JsValue::from_str("val"));
    assert!(app.decode_image(b"not an image", 256).is_null());
    let _ = Function::new_no_args("");
}

/// S6: a chunk the browser store could not take fails the download instead of storing a short blob,
/// and a blob refused for size is not re-requested.
#[wasm_bindgen_test]
async fn blob_sink_fails_on_a_lost_chunk_and_remembers_refused_blobs() {
    use miref_web::host::{HostPort, js::JsHost};
    use miref_web::store::StoreState;
    use miref_web::sync_bridge::WebBlobIo;
    use ref_sync::{BlobIo, SinkOutcome};

    let closes: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let mock = make_mock_host(vec![]);
    let obj: Object = mock.host.clone().unchecked_into();
    let open_cb = Closure::wrap(Box::new(|_b: String, h: String, _t: f64| if h.starts_with('f') { -1.0 } else { 3.0 })
        as Box<dyn FnMut(String, String, f64) -> f64>);
    Reflect::set(&obj, &"blobOpen".into(), open_cb.as_ref()).unwrap();
    let write_cb = Closure::wrap(Box::new(|_s: f64, _c: JsValue| false) as Box<dyn FnMut(f64, JsValue) -> bool>);
    Reflect::set(&obj, &"blobWrite".into(), write_cb.as_ref()).unwrap();
    let closes_c = closes.clone();
    let close_cb = Closure::wrap(Box::new(move |_s: f64, ok: bool| closes_c.borrow_mut().push(ok)) as Box<dyn FnMut(f64, bool)>);
    Reflect::set(&obj, &"blobClose".into(), close_cb.as_ref()).unwrap();

    let host: Rc<dyn HostPort> = Rc::new(JsHost::from_js(obj.into()).unwrap());
    let io = WebBlobIo::new(host, Rc::new(RefCell::new(StoreState::default())));

    let good = "a".repeat(64);
    let mut sink = io.open_sink("b1", &good, 0, 10).await.expect("sink opens");
    assert!(sink.write(b"chunk").await.is_err(), "a lost chunk fails the sink");
    assert!(sink.finish(SinkOutcome::Complete).await.is_err(), "Complete after a lost chunk is refused");
    assert_eq!(*closes.borrow(), vec![false], "the host sink is aborted exactly once");

    let big = "f".repeat(64);
    assert!(!io.has("b1", &big));
    assert!(io.open_sink("b1", &big, 0, 1 << 40).await.is_err(), "over-cap blob is refused");
    assert!(io.has("b1", &big), "a refused blob is not fetched again this session");
    drop((open_cb, write_cb, close_cb));
}

// ---------------------------------------------------------------- step 2 (E9): the glue for editing

/// The step-1 mock plus `blobPut` (recorded, then indexed), `blobSize` and `blobRead`.
struct EditHost {
    mock: JsMockHost,
    puts: Rc<RefCell<Vec<(String, String, Vec<u8>)>>>,
    _closures: Vec<JsValue>,
}

fn make_edit_host() -> EditHost {
    let mock = make_mock_host(vec![]);
    let obj: Object = mock.host.clone().unchecked_into();
    let puts: Rc<RefCell<Vec<(String, String, Vec<u8>)>>> = Rc::new(RefCell::new(Vec::new()));
    let mut closures = Vec::new();

    let puts_c = puts.clone();
    let put_cb = Closure::wrap(Box::new(move |board: String, hash: String, bytes: Uint8Array| {
        puts_c.borrow_mut().push((board, hash, bytes.to_vec()));
    }) as Box<dyn FnMut(String, String, Uint8Array)>);
    Reflect::set(&obj, &"blobPut".into(), put_cb.as_ref()).unwrap();
    closures.push(put_cb.into_js_value());

    let puts_c = puts.clone();
    let has_cb = Closure::wrap(Box::new(move |board: String, hash: String| {
        puts_c.borrow().iter().any(|(b, h, _)| *b == board && *h == hash)
    }) as Box<dyn FnMut(String, String) -> bool>);
    Reflect::set(&obj, &"blobHas".into(), has_cb.as_ref()).unwrap();
    closures.push(has_cb.into_js_value());

    let puts_c = puts.clone();
    let size_cb = Closure::wrap(Box::new(move |board: String, hash: String| {
        puts_c.borrow().iter().find(|(b, h, _)| *b == board && *h == hash).map_or(JsValue::NULL, |(_, _, v)| {
            JsValue::from_f64(v.len() as f64)
        })
    }) as Box<dyn FnMut(String, String) -> JsValue>);
    Reflect::set(&obj, &"blobSize".into(), size_cb.as_ref()).unwrap();
    closures.push(size_cb.into_js_value());

    let puts_c = puts.clone();
    let read_cb = Closure::wrap(Box::new(move |board: String, hash: String, offset: f64, length: f64| {
        let slice = puts_c.borrow().iter().find(|(b, h, _)| *b == board && *h == hash).map(|(_, _, v)| {
            let start = (offset as usize).min(v.len());
            let end = (start + length as usize).min(v.len());
            Uint8Array::from(&v[start..end]).into()
        });
        js_sys::Promise::resolve(&slice.unwrap_or(JsValue::NULL))
    }) as Box<dyn FnMut(String, String, f64, f64) -> js_sys::Promise>);
    Reflect::set(&obj, &"blobRead".into(), read_cb.as_ref()).unwrap();
    closures.push(read_cb.into_js_value());

    EditHost { mock, puts, _closures: closures }
}

fn node(id: &str, kind: &str, x: f64, y: f64, w: f64, h: f64, asset: Option<&str>, text: &str) -> ref_editor::Node {
    serde_json::from_value(serde_json::json!({
        "id": id, "kind": kind, "x": x, "y": y, "width": w, "height": h, "rotation": 0.0, "opacity": 1.0,
        "z": 0.0, "locked": false, "name": id, "fill": "transparent", "stroke": "transparent",
        "strokeWidth": 0.0, "text": text, "fontSize": 14.0, "points": [], "asset": asset, "url": null,
        "comment": ""
    }))
    .expect("node")
}

fn png_bytes(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, 90, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png).expect("png");
    out.into_inner()
}

/// An app on a board where this device's guest role is `role`, 1280x800 viewport.
fn edit_app(board: &str, items: Vec<ref_editor::Node>, role: Role) -> (App, EditHost) {
    let (owner_key, me_key) = ([41u8; 32], [42u8; 32]);
    let (files, link) = seed_board_with_role(board, &owner_key, &me_key, items, role);
    let host = make_edit_host();
    let app = App::new(host.mock.host.clone(), make_options(&me_key, files)).expect("App::new");
    app.set_viewport(1280.0, 800.0, 2.0, None, None, None, None);
    app.open_link(&link, "Ada");
    (app, host)
}

fn center(app: &App, id: &str) -> [f64; 2] {
    app.with_core(|c| {
        let item = c.core().board().and_then(|b| b.get(id)).expect("item");
        c.core().camera().to_screen([item.x + item.width / 2.0, item.y + item.height / 2.0])
    })
    .expect("core")
}

fn item_xy(app: &App, id: &str) -> [f64; 2] {
    app.with_core(|c| c.core().board().and_then(|b| b.get(id)).map(|i| [i.x, i.y]).expect("item")).expect("core")
}

fn has_item_frame(frames: &Array) -> bool {
    (0..frames.length()).any(|i| {
        let bytes = frames.get(i).dyn_into::<Uint8Array>().expect("frame").to_vec();
        ref_canvas::protocol::decode(&bytes).is_ok_and(|f| {
            f.ops.iter().any(|op| matches!(op, ref_canvas::protocol::Op::Node(n) if n.parent == ref_scene::board::WORLD))
        })
    })
}

fn effect_kinds(effects: &Array) -> Vec<String> {
    (0..effects.length())
        .filter_map(|i| Reflect::get(&effects.get(i), &"kind".into()).ok().and_then(|v| v.as_string()))
        .collect()
}

fn drag(app: &App, from: [f64; 2], by: [f64; 2]) {
    app.pointer("down", 1, from[0], from[1], 0, 0, "mouse", 1, 0.0);
    app.pointer("move", 1, from[0] + by[0] / 2.0, from[1] + by[1] / 2.0, 0, 0, "mouse", 1, 0.0);
    app.pointer("move", 1, from[0] + by[0], from[1] + by[1], 0, 0, "mouse", 1, 0.0);
}

#[wasm_bindgen_test]
fn linked_preview_switches_to_the_original_on_blob_ready() {
    use ref_canvas::protocol::{Content, Op, decode};
    let board = "linked_display";
    let original_bytes = png_bytes(4, 3);
    let preview_bytes = png_bytes(2, 2);
    let original = blake3::hash(&original_bytes).to_hex().to_string();
    let preview = blake3::hash(&preview_bytes).to_hex().to_string();
    let mut image = node("photo", "image", 0., 0., 150., 100., Some(&original), "");
    image.linked_image = Some(ref_editor::LinkedImage {
        for_asset: original.clone(),
        preview: preview.clone(),
        binding: "0000000000000001-1".into(),
    });
    let (app, host) = edit_app(board, vec![image], Role::Viewer);
    let version = app.with_core(|c| c.core().board().unwrap().version()).unwrap();
    let _ = app.take_frames();
    for (hash, bytes) in [(&preview, preview_bytes), (&original, original_bytes)] {
        host.puts.borrow_mut().push((board.into(), hash.to_string(), bytes));
        app.blob_ready(board, hash);
        let frames = app.take_frames();
        let sources: Vec<_> = (0..frames.length()).flat_map(|i| {
            let bytes = frames.get(i).dyn_into::<Uint8Array>().unwrap().to_vec();
            decode(&bytes).unwrap().ops.into_iter().filter_map(|op| match op {
                Op::Content(_, Content::Image(image)) => Some(image.source),
                _ => None,
            })
        }).collect();
        assert_eq!(sources.last(), Some(hash));
    }
    assert_eq!(app.with_core(|c| c.core().board().unwrap().version()).unwrap(), version);
}

#[wasm_bindgen_test]
fn edit_a_editor_record_gives_the_dock_an_items_frame_and_one_doc_viewer_neither() {
    let items = vec![node("img", "image", 0.0, 0.0, 400.0, 300.0, Some(&"a".repeat(64)), "")];
    for role in [Role::Editor, Role::Viewer] {
        let editor = role == Role::Editor;
        let (app, _host) = edit_app("edit_a", items.clone(), role);
        let panels: Vec<String> = app.panels().iter().filter_map(|v| v.as_string()).collect();
        assert_eq!(panels.iter().any(|p| p == "dock"), editor, "dock for {role:?}: {panels:?}");
        app.take_frames();
        let at = center(&app, "img");
        // Select it, then drag the selected item.
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1, 0.0);
        app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", 1, 0.0);
        drag(&app, at, [80.0, 60.0]);
        app.pointer("up", 1, at[0] + 80.0, at[1] + 60.0, 0, 0, "mouse", 1, 0.0);
        assert_eq!(has_item_frame(&app.take_frames()), editor, "items frame for {role:?}");
        app.tick(1_700_000_001_000.0);
        let docs = app.with_core(|c| c.sync_bridge().queued_docs()).unwrap();
        assert_eq!(docs, usize::from(editor), "Doc for the bridge for {role:?}");
    }
}

#[wasm_bindgen_test]
fn edit_b_cancel_during_a_move_leaves_the_document_version() {
    let items = vec![node("img", "image", 0.0, 0.0, 400.0, 300.0, Some(&"a".repeat(64)), "")];
    let (app, _host) = edit_app("edit_b", items, Role::Editor);
    let version = app.with_core(|c| c.core().board().unwrap().version()).unwrap();
    let before = item_xy(&app, "img");
    let at = center(&app, "img");
    drag(&app, at, [90.0, 50.0]);
    app.pointer("cancel", 1, at[0] + 90.0, at[1] + 50.0, 0, 0, "mouse", 0, 0.0);
    assert_eq!(app.with_core(|c| c.core().board().unwrap().version()).unwrap(), version);
    assert_eq!(item_xy(&app, "img"), before);
}

#[wasm_bindgen_test]
fn edit_c_dropped_png_after_prime_media_adds_one_item_and_leaves_no_bytes_in_wasm() {
    let (app, host) = edit_app("edit_c", vec![], Role::Editor);
    let png = png_bytes(64, 48);
    let media = miref_web::prepare_media_js(&png);
    let hash = Reflect::get(&media, &"hash".into()).unwrap().as_string().unwrap();
    app.prime_media(&hash, Reflect::get(&media, &"dhash".into()).unwrap());
    let store_before = app.store_bytes();

    let payload = Object::new();
    let file = Object::new();
    Reflect::set(&file, &"name".into(), &"photo.png".into()).unwrap();
    Reflect::set(&file, &"bytes".into(), &Uint8Array::from(png.as_slice())).unwrap();
    let files = Array::new();
    files.push(&file);
    Reflect::set(&payload, &"files".into(), &files).unwrap();
    Reflect::set(&payload, &"urls".into(), &Array::new()).unwrap();
    Reflect::set(&payload, &"html".into(), &JsValue::NULL).unwrap();
    Reflect::set(&payload, &"text".into(), &JsValue::NULL).unwrap();
    let at = Object::new();
    Reflect::set(&at, &"x".into(), &JsValue::from_f64(300.0)).unwrap();
    Reflect::set(&at, &"y".into(), &JsValue::from_f64(200.0)).unwrap();
    Reflect::set(&payload, &"at".into(), &at).unwrap();
    Reflect::set(&payload, &"fromPaste".into(), &JsValue::FALSE).unwrap();
    app.drop(payload.into());

    let assets = app
        .with_core(|c| c.core().board().unwrap().items().iter().map(|i| i.asset.clone()).collect::<Vec<_>>())
        .unwrap();
    assert_eq!(assets, vec![Some(hash.clone())], "one item added");
    let puts = host.puts.borrow();
    assert_eq!(puts.len(), 1, "Host.blobPut once");
    assert_eq!((puts[0].0.as_str(), puts[0].1.as_str(), puts[0].2.len()), ("edit_c", hash.as_str(), png.len()));
    assert!(app.store_bytes() < store_before + png.len() as f64, "the blob must not stay in the wasm store");
}

#[wasm_bindgen_test]
fn edit_d_double_click_on_a_note_begins_an_edit_text_input_changes_it_blur_ends() {
    let items = vec![node("note", "note", 0.0, 0.0, 240.0, 160.0, None, "hi")];
    let (app, _host) = edit_app("edit_d", items, Role::Editor);
    app.take_effects();
    let at = center(&app, "note");
    for clicks in [1, 2] {
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks, 0.0);
        app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks, 0.0);
    }
    let effects = app.take_effects();
    let begin = (0..effects.length())
        .map(|i| effects.get(i))
        .find(|e| Reflect::get(e, &"kind".into()).ok().and_then(|v| v.as_string()).as_deref() == Some("beginEdit"))
        .unwrap_or_else(|| panic!("beginEdit expected, got {:?}", effect_kinds(&effects)));
    assert_eq!(Reflect::get(&begin, &"id".into()).unwrap().as_string().as_deref(), Some("note"));
    assert_eq!(Reflect::get(&begin, &"text".into()).unwrap().as_string().as_deref(), Some("hi"));
    assert!(Reflect::get(&begin, &"selStart".into()).unwrap().as_f64().is_some());

    app.text_input("abc");
    let text = app.with_core(|c| c.core().board().unwrap().get("note").unwrap().text.clone()).unwrap();
    assert_eq!(text, "abc");
    app.text_selection(3.0, 3.0);
    app.text_blur();
    assert_eq!(app.with_core(|c| c.editing().map(str::to_owned)).unwrap(), None);
}

#[wasm_bindgen_test]
fn edit_e_overlay_during_a_drag_parses_and_holds_a_guide_or_the_xy_label() {
    let items = vec![
        node("img", "image", 0.0, 0.0, 400.0, 300.0, Some(&"a".repeat(64)), ""),
        node("other", "image", 600.0, 0.0, 400.0, 300.0, Some(&"b".repeat(64)), ""),
    ];
    let (app, _host) = edit_app("edit_e", items, Role::Editor);
    let at = center(&app, "img");
    drag(&app, at, [60.0, 3.0]);
    let json = app.overlay().expect("overlay during a drag");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("overlay JSON");
    let parts = parsed["parts"].as_array().expect("parts");
    assert!(
        parts.iter().any(|p| p["kind"] == "line" || (p["kind"] == "label" && p["style"] == "hud")),
        "guide or X/Y label expected: {json}"
    );
    assert!(parsed["cursor"].is_string());
    app.pointer("up", 1, at[0] + 60.0, at[1] + 3.0, 0, 0, "mouse", 1, 0.0);
}

#[wasm_bindgen_test]
fn edit_f_prepare_media_equals_the_cores_hash_size_and_dhash() {
    let png = png_bytes(64, 48);
    let media = miref_web::prepare_media_js(&png);
    let get = |k: &str| Reflect::get(&media, &k.into()).unwrap();
    let (mime, w, h) = ref_core::library::sniff_mime_and_dims(&png);
    assert_eq!(get("hash").as_string().unwrap(), blake3::hash(&png).to_hex().to_string());
    assert_eq!(get("mime").as_string().unwrap(), mime);
    assert_eq!([get("width").as_f64().unwrap(), get("height").as_f64().unwrap()], [w, h]);
    assert_eq!([w, h], [64.0, 48.0]);
    let core_dhash = ref_core::dedup::dhash_image(&image::load_from_memory(&png).unwrap()).expect("dhash");
    let dhash = u64::try_from(get("dhash").dyn_into::<js_sys::BigInt>().expect("bigint")).unwrap();
    assert_eq!(dhash, core_dhash);
}

#[wasm_bindgen_test]
fn edit_g_flush_writes_the_snapshot_through_store_write() {
    let items = vec![node("img", "image", 0.0, 0.0, 400.0, 300.0, Some(&"a".repeat(64)), "")];
    let (app, host) = edit_app("edit_g", items, Role::Editor);
    let at = center(&app, "img");
    drag(&app, at, [50.0, 50.0]);
    app.pointer("up", 1, at[0] + 50.0, at[1] + 50.0, 0, 0, "mouse", 1, 0.0);
    host.mock.writes.borrow_mut().clear();
    app.flush();
    assert!(
        host.mock.writes.borrow().iter().any(|(n, b)| n == "boards/edit_g/doc.loro" && b.is_some()),
        "flush must write the snapshot"
    );
    let pending = app.pending();
    assert!(Reflect::get(&pending, &"unsent".into()).unwrap().as_bool().is_some());
    assert!(Reflect::get(&pending, &"uploads".into()).unwrap().is_array());
}

/// Serving a blob reads it back through `Host.blobRead` in 256 KB slices, sized by `Host.blobSize`.
#[wasm_bindgen_test]
async fn edit_blob_source_reads_through_blob_read_in_slices() {
    use miref_web::host::{HostPort, js::JsHost};
    use miref_web::store::StoreState;
    use miref_web::sync_bridge::{SERVE_SLICE, WebBlobIo};
    use ref_sync::BlobIo;

    let host = make_edit_host();
    let bytes: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
    let hash = blake3::hash(&bytes).to_hex().to_string();
    host.puts.borrow_mut().push(("b1".into(), hash.clone(), bytes.clone()));
    let js: Rc<dyn HostPort> = Rc::new(JsHost::from_js(host.mock.host.clone()).unwrap());
    let io = WebBlobIo::new(js, Rc::new(RefCell::new(StoreState::default())));
    assert!(io.open_source("b1", &"e".repeat(64), 0).await.unwrap().is_none(), "unknown blob: none");
    let mut source = io.open_source("b1", &hash, 0).await.unwrap().expect("source");
    assert_eq!(source.total(), bytes.len() as u64);
    let mut out = Vec::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = source.read(&mut buf).await.expect("read");
        if n == 0 {
            break;
        }
        assert!(n as u64 <= SERVE_SLICE);
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, bytes);
}

#[wasm_bindgen_test]
fn re3_3_reentrant_host_wake_does_not_panic_in_drain_and_spawn() {
    let mock = make_mock_host(vec![]);
    let obj: Object = mock.host.clone().unchecked_into();
    let app_slot: Rc<RefCell<Option<Rc<App>>>> = Rc::new(RefCell::new(None));
    let entered = Rc::new(RefCell::new(0u32));

    let slot_c = app_slot.clone();
    let entered_c = entered.clone();
    let wake_cb = Closure::wrap(Box::new(move || {
        let mut count = entered_c.borrow_mut();
        if *count == 0 {
            *count += 1;
            if let Some(app) = slot_c.borrow().as_ref() {
                // Re-enter a mutating method while the outer call still holds `RefCell::borrow_mut`.
                app.flush();
                app.tick(1_700_000_002_000.0);
            }
        }
    }) as Box<dyn FnMut()>);
    Reflect::set(&obj, &"wake".into(), wake_cb.as_ref()).unwrap();

    let (owner_key, me_key) = ([41u8; 32], [42u8; 32]);
    let items = vec![node("note", "note", 0.0, 0.0, 240.0, 160.0, None, "hello")];
    let (files, link) = seed_board_with_role("re3_3", &owner_key, &me_key, items, Role::Editor);
    let app = Rc::new(App::new(obj.into(), make_options(&me_key, files)).expect("App::new"));
    *app_slot.borrow_mut() = Some(app.clone());

    app.set_viewport(1280.0, 800.0, 2.0, None, None, None, None);
    app.open_link(&link, "Ada");
    assert!(*entered.borrow() > 0, "wake callback must have re-entered App without panicking");
    *app_slot.borrow_mut() = None;
    drop(wake_cb);
}

#[wasm_bindgen_test]
fn re3_4_wasm_backward_text_selection_sends_anchor_first() {
    let items = vec![node("note", "note", 0.0, 0.0, 240.0, 160.0, None, "line one\nline two")];
    let (app, _host) = edit_app("re3_4_wasm", items, Role::Editor);
    app.take_effects();
    let at = center(&app, "note");
    for clicks in [1, 2] {
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks, 0.0);
        app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks, 0.0);
    }
    app.take_effects();

    // Shift+Up from end of "line one\nline two" selects backward -> start > end.
    assert!(app.text_key("ArrowUp", "ArrowUp", u32::from(ref_core::nav::SHIFT)));
    let effects = app.take_effects();
    let sel = (0..effects.length())
        .map(|i| effects.get(i))
        .find(|e| Reflect::get(e, &"kind".into()).ok().and_then(|v| v.as_string()).as_deref() == Some("textSelection"))
        .unwrap_or_else(|| panic!("textSelection expected, got {:?}", effect_kinds(&effects)));
    let start = Reflect::get(&sel, &"start".into()).unwrap().as_f64().unwrap();
    let end = Reflect::get(&sel, &"end".into()).unwrap().as_f64().unwrap();
    assert!(start > end, "expected backward start > end, got {start}..{end}");
}

/// `WebDevice::dh` in wasm gives the native known answer (seed 0x11 with the node key of seed 0x22).
#[wasm_bindgen_test]
fn keeper_dh_agrees_with_the_native_known_answer() {
    use ref_core::Device;
    let host = miref_web::host::js::JsHost::from_js(make_mock_host(vec![]).host).unwrap();
    let device = miref_web::device::WebDevice::new([0x11; 32], Rc::new(host), Rc::new(RefCell::new(String::new())));
    let bob: [u8; 32] = ref_keep::decode_hex_exact(&ref_sync::node_id_from_key(&[0x22; 32])).unwrap();
    let shared = device.dh(&bob).unwrap();
    assert_eq!(ref_keep::encode_hex(&shared), "e4f89e666efa723bce776c3df12d9313a2416965d9acc2279388230b8a136262");
}

//! Core speed in the browser (web edit spec 3.1), printed as a table. Ignored unless `MIREF_BENCH=1` is set when
//! the test is built; run it with `bash scripts/bench_web.sh` (same build flags as `scripts/build_web.sh`).
#![cfg(target_arch = "wasm32")]

use ref_core::action::Action;
use ref_core::doc::Board;
use ref_core::gesture::{Button, Pointer};
use ref_core::tool::{Tool, place};
use ref_core::{Capabilities, Core, Effect, Event, Store, library};
use ref_scene::SceneBuilder;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen_test::*;

wasm_bindgen_test_configure!(run_in_browser);

#[derive(Clone, Default)]
struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.into());
        Ok(())
    }
}

fn now() -> f64 {
    let perf = js_sys::Reflect::get(&js_sys::global(), &"performance".into()).expect("performance");
    let f = js_sys::Reflect::get(&perf, &"now".into()).expect("now").unchecked_into::<js_sys::Function>();
    f.call0(&perf).expect("now()").as_f64().expect("number")
}

/// Mean milliseconds of `f` over `n` runs.
fn ms(n: u32, mut f: impl FnMut()) -> f64 {
    let t = now();
    for _ in 0..n { f(); }
    (now() - t) / n as f64
}

fn ptr(at: [f64; 2]) -> Pointer {
    Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None }
}

/// A board of `n` items on a grid, one in ten a note, the web editor capabilities, viewport 1280 x 800.
fn board(n: usize) -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    let cols = (n as f64).sqrt().ceil() as usize;
    let items = (0..n).map(|i| {
        let tool = if i % 10 == 0 { Tool::Note } else { Tool::Rectangle };
        let mut item = place(tool, [160., 120.], 1.0, 0).expect("item");
        item.id = format!("i{i}");
        (item.x, item.y) = ((i % cols) as f64 * 180., (i / cols) as f64 * 140.);
        (item.width, item.height) = (160., 120.);
        item
    }).collect();
    let effects = library::create_fixture(&mut core, "bench", items);
    assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "fixture: {effects:?}");
    core.set_camera(ref_core::camera::Camera { x: 0., y: 0., zoom: 1., flip_x: false });
    core
}

fn kb(bytes: usize) -> String { format!("{} KB", bytes / 1024) }

fn run(n: usize) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut core = board(n);
    let mut sb = SceneBuilder::new([1280., 800.], 1.0);
    let mut frame_len = 0;
    let _ = sb.all(&core); // warm-up
    let t = ms(10, || frame_len = sb.all(&core).map_or(0, |f| f.len()));
    rows.push(("Full frame (`SceneBuilder::all`)".into(), format!("{t:.2} ms, {}", kb(frame_len))));

    // Drag one item: item i0 sits at the origin; every move re-renders the changed items.
    let ui = core.ui_state(false, false);
    let state = ui.clone();
    core.dispatch(Event::PointerDown(ptr([40., 30.])), &state);
    let mut step = 0.0;
    let drag = ms(50, || {
        step += 2.0;
        for e in core.dispatch(Event::PointerMove(ptr([40. + step, 30. + step])), &state) {
            if let Effect::Items { changed, .. } = e { let _ = sb.items(&core, &changed); }
        }
    });
    rows.push(("Drag one item, per move, frame included".into(), format!("{drag:.2} ms")));
    let moved = core.board().and_then(|b| b.get("i0")).map(|i| (i.x, i.y));
    assert_eq!(core.drag_view().is_some(), true, "the drag started");
    let _ = moved;
    let commit = ms(1, || { core.dispatch(Event::PointerUp(ptr([40. + step, 30. + step])), &state); });
    rows.push(("Commit one move (pointer up)".into(), format!("{commit:.2} ms")));

    let idle = ms(20, || { core.dispatch(Event::Tick, &state); });
    // A committed change makes the next tick save.
    let fresh = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Undo), &fresh);
    let save = ms(1, || { core.dispatch(Event::Tick, &state); });
    rows.push(("`Event::Tick`, nothing changed / with a save".into(), format!("{idle:.2} / {save:.2} ms")));

    // Drag all items.
    core.dispatch(Event::Run(Action::SelectAll), &state);
    let (gx, gy) = core.board().and_then(|b| b.get("i0")).map(|i| (i.x + 40., i.y + 30.)).expect("i0");
    core.dispatch(Event::PointerDown(ptr([gx, gy])), &state);
    let mut step = 0.0;
    let all = ms(10, || {
        step += 2.0;
        core.dispatch(Event::PointerMove(ptr([gx + step, gy + step])), &state);
        let _ = sb.view(&core);
    });
    rows.push(("Drag **all** items, per move".into(), format!("{all:.2} ms")));
    assert!(core.selection().len() == n && core.drag_view().is_some(),
        "all {n} items are selected and dragged (selected {}, dragging {})", core.selection().len(), core.drag_view().is_some());
    let commit_all = ms(1, || { core.dispatch(Event::PointerUp(ptr([gx + step, gy + step])), &state); });
    let moved = core.board().and_then(|b| b.get("i0")).map(|i| (i.x, i.y)).expect("i0");
    let mut fx: Vec<Effect> = Vec::new();
    let undo_all = ms(1, || { fx = core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false)); });
    let back = core.board().and_then(|b| b.get("i0")).map(|i| (i.x, i.y)).expect("i0");
    assert!(!fx.is_empty());
    assert_ne!(moved, back, "undo reverted the move of all items");
    rows.push(("Commit all / undo all".into(), format!("{commit_all:.0} / {undo_all:.0} ms")));
    let snap = core.board().map(Board::snapshot).and_then(Result::ok).map_or(0, |s| s.len());
    rows.push(("Document snapshot".into(), kb(snap)));
    rows
}

/// A JPEG of w x h made of smooth colour with deterministic noise, so it compresses like a photo (3 to 4 MB at 12 MP).
fn photo(w: u32, h: u32) -> Vec<u8> {
    let mut seed = 0x2545_f491_u32;
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let n = (seed >> 24) as i32 % 48 - 24;
        let c = |v: u32| (v as i32 + n).clamp(0, 255) as u8;
        image::Rgb([c(x * 255 / w), c(y * 255 / h), c((x + y) * 255 / (w + h))])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92).encode_image(&img).expect("jpeg");
    out
}

fn photo_row(w: u32, h: u32) -> String {
    let bytes = photo(w, h);
    let mut core = board(10);
    let hash = ms(1, || { let _ = blake3::hash(&bytes); });
    let dhash = ms(1, || { let _ = ref_core::dedup::dhash_from_bytes(&bytes); });
    let state = core.ui_state(false, false);
    let whole = ms(1, || {
        core.dispatch(Event::File { purpose: "drop".into(), name: "photo.jpg".into(), bytes: bytes.clone() }, &state);
    });
    format!("| {w} x {h} JPEG, {:.2} MB | {hash:.1} ms | {dhash:.0} ms | {whole:.0} ms |", bytes.len() as f64 / 1e6)
}

#[wasm_bindgen_test]
fn core_speed_table() {
    if option_env!("MIREF_BENCH") != Some("1") {
        console_log!("bench skipped: build with MIREF_BENCH=1 (scripts/bench_web.sh)");
        return;
    }
    let (a, b) = (run(500), run(2000));
    let mut out = String::from("\nMIREF_BENCH core speed (wasm, this browser)\n\n| Step | 500 items | 2,000 items |\n|---|---|---|\n");
    for ((step, x), (_, y)) in a.iter().zip(&b) { out += &format!("| {step} | {x} | {y} |\n"); }
    out += "\n| Photo | blake3 | `dedup::dhash_from_bytes` (full decode) | Whole event |\n|---|---|---|---|\n";
    out += &photo_row(4032, 3024);
    out += "\n";
    out += &photo_row(2048, 1536);
    out += "\n";
    console_log!("{out}");
}

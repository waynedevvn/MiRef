//! Writes canvas frames for the core fixtures into a folder, for the web frame player's tests.
//!
//! `cargo run -p ref-scene --example dump_frames -- <folder>` (default `web/tests/fixtures/frames`) writes
//! `NN-<name>.bin` (one frame each) and `summary.json`: per frame its file, bytes, node count, image count,
//! graphics draw count and text run count, counted from the bytes by the parser below.
use ref_core::{Core, Event, Store, action::Action, fixtures, library};
use ref_scene::SceneBuilder;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Clone, Default)]
struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

const SIZE: [f32; 2] = [1280., 800.];

fn core(theme: &str) -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let _ = core.dispatch(Event::Set("theme".into(), ref_core::settings::Value::Text(theme.into())), &Default::default());
    let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    core
}
fn fit(core: &mut Core) { let _ = core.dispatch(Event::Run(Action::FitAll), &Default::default()); }

/// 500 image items on a grid: the frame the player's pan speed is measured on.
fn many_images(core: &mut Core) {
    let items = (0..500).map(|n| serde_json::from_value(serde_json::json!({
        "id": format!("img-{n}"), "kind": "image", "x": (n % 25) as f64 * 220., "y": (n / 25) as f64 * 160.,
        "width": 200, "height": 140, "rotation": 0, "opacity": 1, "z": n, "locked": false, "name": format!("Plate {n}"),
        "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 16, "points": [],
        "asset": format!("{:064x}", n + 1), "url": null, "comment": ""
    })).expect("valid image item")).collect();
    let _ = library::create_fixture(core, "500 images", items);
}

#[derive(Default, serde::Serialize)]
struct Summary { file: String, name: String, bytes: usize, nodes: usize, images: usize, draws: usize, text_runs: usize }

/// Counts what a frame carries; panics on anything the format does not allow (ops 1 to 9).
fn count(bytes: &[u8]) -> Summary {
    struct R<'a>(&'a [u8], usize);
    impl R<'_> {
        fn take(&mut self, n: usize) -> &[u8] { let s = &self.0[self.1..self.1 + n]; self.1 += n; s }
        fn u8(&mut self) -> u8 { self.take(1)[0] }
        fn u32(&mut self) -> u32 { u32::from_le_bytes(self.take(4).try_into().unwrap()) }
        fn skip(&mut self, n: usize) { self.1 += n; }
        fn str(&mut self) { let n = self.u32() as usize; self.skip(n); }
    }
    let mut r = R(bytes, 0);
    assert_eq!((r.u32(), r.u32()), (0x4643_524d, 1), "frame magic and version");
    r.skip(24);
    let mut s = Summary { bytes: bytes.len(), ..Default::default() };
    loop {
        match r.u8() {
            1 => { s.nodes += 1; r.skip(4 + 4 + 1 + 1 + 8 + 4 + 48 + 4 + 4); }
            2 => r.skip(4),
            3 => {
                r.skip(4);
                for _ in 0..r.u32() {
                    s.draws += 1;
                    match r.u8() {
                        0 | 2 => r.skip(16),
                        1 => r.skip(20),
                        3 | 4 => for _ in 0..r.u32() { r.skip(1); let n = r.u32() as usize; r.skip(n * 8); },
                        g => panic!("unknown geometry {g}"),
                    }
                    r.skip(12);
                }
            }
            4 => { s.images += 1; r.skip(4 + 2); r.str(); r.skip(8 + 8 + 16 + 1 + 4); }
            5 => { r.skip(4); for _ in 0..r.u32() { s.text_runs += 1; r.str(); r.str(); r.skip(4 + 2 + 1 + 4 + 4 + 4 + 4); } }
            6 => r.skip(4 + 1 + 20),
            7 => { r.skip(4); let n = r.u32() as usize; r.skip(n * 20); }
            8 => { assert_eq!(r.1, bytes.len(), "bytes after END"); return s; }
            9 => {}
            op => panic!("unknown op {op}"),
        }
    }
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "web/tests/fixtures/frames".into()));
    std::fs::create_dir_all(&dir).expect("output folder");
    let mut frames: Vec<(String, Vec<u8>)> = Vec::new();
    for theme in ["dark", "light"] {
        let mut c = core(theme);
        let _ = fixtures::open_board(&mut c);
        fit(&mut c);
        let mut scene = SceneBuilder::new(SIZE, 2.);
        frames.push((format!("board-{theme}-fit-all"), scene.all(&c).expect("board open")));
        fixtures::select_named(&mut c, &[fixtures::HERO]);
        frames.push((format!("board-{theme}-fit-selected"), scene.view(&c)));
        fixtures::demo_camera(&mut c);
        frames.push((format!("board-{theme}-demo-all"), scene.all(&c).expect("board open")));
    }
    let mut c = core("dark");
    let _ = fixtures::open_board(&mut c);
    fixtures::table_camera(&mut c);
    frames.push(("table".into(), SceneBuilder::new(SIZE, 2.).all(&c).expect("board open")));
    let mut c = core("dark");
    many_images(&mut c);
    fit(&mut c);
    let mut scene = SceneBuilder::new(SIZE, 2.);
    frames.push(("images-500-all".into(), scene.all(&c).expect("board open")));
    frames.push(("images-500-view".into(), scene.view(&c)));
    frames.push(("empty".into(), SceneBuilder::new(SIZE, 2.).clear(&core("dark"))));

    let summary: Vec<Summary> = frames.iter().enumerate().map(|(n, (name, bytes))| {
        let file = format!("{n:02}-{name}.bin");
        std::fs::write(dir.join(&file), bytes).expect("write frame");
        Summary { file, name: name.clone(), ..count(bytes) }
    }).collect();
    std::fs::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary).unwrap()).expect("write summary");
    for s in &summary { println!("{} {} bytes, {} nodes, {} images, {} text runs", s.file, s.bytes, s.nodes, s.images, s.text_runs); }
}

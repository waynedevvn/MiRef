//! Open-speed benchmark for big boards (ignored by default).
//!
//! `cargo test --release -p ref-core --test it open_bench:: -- --ignored --nocapture`
//!
//! Drives the same core calls as the desktop shell (`spikes/gpui-native`):
//! * import: `library::file("import")` with async import on -> `Effect::RunBoardImport`
//!   -> (shell import thread) `prepare_board_import` + blob writes through an atomic,
//!   fsync'ing disk store -> `Event::ImportFinish` -> `commit_prepared_import` -> `library::open`
//!   -> `Action::FitAll` (what `on_board_changed` runs before the first frame is sent).
//! * reopen: a fresh `Core` on the same library folder (like a relaunch), `Event::OpenBoard(id)`
//!   -> `library::open` -> `Action::FitAll`.
//!
//! Not covered (shell/GPU, not headless): building the canvas frame (`send_all`), image
//! decode, mip/thumbnail loading and GPU upload — the renderer does those lazily after the
//! board is open.
//!
//! Generated data lives in a temp dir that is removed at the end.

use ref_core::action::Action;
use ref_core::{Core, Device, Effect, Event, Store};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Disk store mirroring the shell's `FileStore`: atomic temp-file write + fsync + rename + dir fsync.
struct DiskStore(PathBuf);

impl Store for DiskStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.0.join(name)).ok()
    }
    fn exists(&self, name: &str) -> bool {
        self.0.join(name).is_file()
    }
    fn size(&self, name: &str) -> Option<u64> {
        fs::metadata(self.0.join(name)).ok().filter(|m| m.is_file()).map(|m| m.len())
    }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        let path = self.0.join(name);
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        let temp = path.with_file_name(format!(".{}.tmp", path.file_name().unwrap().to_string_lossy()));
        {
            let mut file = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&temp)?;
            file.write_all(bytes)?;
            file.flush()?;
            file.sync_all()?;
        }
        fs::rename(&temp, &path)?;
        fs::File::open(parent)?.sync_all()
    }
    fn list(&self, dir: &str) -> Vec<String> {
        fs::read_dir(self.0.join(dir))
            .map(|it| it.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
            .unwrap_or_default()
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        let path = self.0.join(name);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(_) => Ok(()),
        }
    }
}

struct Clock;
impl Device for Clock {
    fn now_ms(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
    }
    fn node_id(&self) -> String {
        "bench-node".into()
    }
    fn sign(&self, _: &[u8]) -> String {
        String::new()
    }
}

const VIEWPORT: [f64; 4] = [0., 0., 1600., 1000.];

fn new_core(root: &Path) -> Core {
    let mut core = Core::new(Box::new(DiskStore(root.to_path_buf())), 42);
    core.set_device(Box::new(Clock));
    core.set_async_import(true);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Viewport(VIEWPORT), &state);
    core
}

fn assert_ok(effects: &[Effect]) {
    for e in effects {
        if let Effect::Error(msg) = e {
            panic!("core error: {msg}");
        }
    }
}

/// Run the shell's `on_board_changed` core work: fit the whole board into the window.
fn fit_all(core: &mut Core) {
    let state = core.ui_state(false, false);
    assert_ok(&core.dispatch(Event::Run(Action::FitAll), &state));
}

#[derive(Default)]
struct ImportTimes {
    read: Duration,
    prepare: Duration,
    blobs: Duration,
    commit_open: Duration,
    total: Duration,
}

/// Import a board file exactly as the shell does with async import on. Returns the new board id.
fn import(root: &Path, pur: &Path) -> (String, ImportTimes, usize) {
    let mut core = new_core(root);
    let mut t = ImportTimes::default();
    let start = Instant::now();
    let name = pur.file_name().unwrap().to_string_lossy().into_owned();
    let bytes = fs::read(pur).unwrap();
    t.read = start.elapsed();
    let effects = ref_core::library::file(&mut core, "import", &name, bytes);
    assert_ok(&effects);
    let (job_id, board_id, name, bytes) = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::RunBoardImport { job_id, board_id, name, bytes } => Some((job_id, board_id, name, bytes)),
            _ => None,
        })
        .expect("RunBoardImport");
    // Shell import thread.
    let p0 = Instant::now();
    let mut prepared = ref_core::library::prepare_board_import(&board_id, &name, bytes, |_| true).unwrap();
    t.prepare = p0.elapsed();
    let b0 = Instant::now();
    let disk = DiskStore(root.to_path_buf());
    for (hash, blob) in std::mem::take(&mut prepared.blobs) {
        let rel = ref_core::library::blob_path(Some(&board_id), &hash).unwrap();
        disk.write(&rel, &blob).unwrap();
    }
    t.blobs = b0.elapsed();
    // Back on the UI thread.
    let c0 = Instant::now();
    let state = core.ui_state(false, false);
    let effects = core.dispatch(Event::ImportFinish { job_id, result: Ok(prepared) }, &state);
    assert_ok(&effects);
    assert!(effects.contains(&Effect::BoardChanged), "board did not open");
    fit_all(&mut core);
    t.commit_open = c0.elapsed();
    t.total = start.elapsed();
    let items = core.board().unwrap().items().len();
    assert_eq!(core.board_id(), Some(board_id.as_str()));
    (board_id, t, items)
}

/// Open a saved library board from Home in a fresh core (a relaunch). Returns (time, items).
fn reopen(root: &Path, id: &str) -> (Duration, usize) {
    let mut core = new_core(root);
    let start = Instant::now();
    let state = core.ui_state(false, false);
    let effects = core.dispatch(Event::OpenBoard(id.into()), &state);
    assert_ok(&effects);
    assert!(effects.contains(&Effect::BoardChanged), "board did not open");
    fit_all(&mut core);
    let took = start.elapsed();
    (took, core.board().unwrap().items().len())
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A distinct 2400×1600 JPEG: per-image two-colour gradient plus per-pixel noise.
fn gen_jpeg(seed: u64) -> Vec<u8> {
    const W: u32 = 2400;
    const H: u32 = 1600;
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let c0 = [r.next() as u8, r.next() as u8, r.next() as u8];
    let c1 = [r.next() as u8, r.next() as u8, r.next() as u8];
    let amp: i32 = std::env::var("BENCH_NOISE").ok().and_then(|v| v.parse().ok()).unwrap_or(28);
    let img = image::RgbImage::from_fn(W, H, |x, y| {
        let t = (x + y) as f32 / (W + H) as f32;
        let n = r.next();
        let mut px = [0u8; 3];
        for c in 0..3 {
            let base = c0[c] as f32 + (c1[c] as f32 - c0[c] as f32) * t;
            let noise = ((n >> (c * 8)) & 0xff) as i32 * amp / 255 - amp / 2;
            px[c] = (base as i32 + noise).clamp(0, 255) as u8;
        }
        image::Rgb(px)
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&img).unwrap();
    out
}

fn gen_pur(dir: &Path, count: usize) -> (PathBuf, u64) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut jpegs: Vec<(usize, Vec<u8>)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    (t..count).step_by(threads).map(|i| (i, gen_jpeg(i as u64 + 1))).collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    jpegs.sort_by_key(|(i, _)| *i);
    let total: u64 = jpegs.iter().map(|(_, b)| b.len() as u64).sum();
    let cols = 40;
    // The desktop zoom floor (0.02) cannot fit 40 columns at scale 1 in a 1440 px window; the paint
    // bench places images at 0.5 so fit-all shows every one.
    let place: f64 = std::env::var("BENCH_PLACE_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1.);
    let images = jpegs
        .into_iter()
        .map(|(i, bytes)| ref_pur::PurImage {
            source_id: None,
            bytes,
            ext: "jpg".into(),
            name: format!("bench-{i:04}"),
            x: (i % cols) as f64 * 2500. * place,
            y: (i / cols) as f64 * 1700. * place,
            scale_x: place,
            scale_y: place,
            rotation: 0.,
            crop: None,
            z: i as f64,
            grayscale: false,
            placed: true,
            source: String::new(),
            origin: String::new(),
            source_path: String::new(),
            opacity: 1.,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.,
            smooth: true,
        })
        .collect();
    let board = ref_pur::PurBoard {
        version: "2.0".into(),
        images,
        texts: Vec::new(),
        groups: Vec::new(),
        drawings: Vec::new(),
        scene: Default::default(),
        warnings: Vec::new(),
    };
    let bytes = ref_pur::write_v2_bytes(&board, &[]).unwrap();
    let path = dir.join(format!("bench-{count}.pur"));
    fs::write(&path, &bytes).unwrap();
    (path, total)
}

fn stats(mut v: Vec<f64>) -> (f64, f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (v[v.len() / 2], v[0], v[v.len() - 1])
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.
}

fn dir_size(p: &Path) -> u64 {
    fs::read_dir(p)
        .map(|it| {
            it.flatten()
                .map(|e| {
                    let m = e.metadata().unwrap();
                    if m.is_dir() { dir_size(&e.path()) } else { m.len() }
                })
                .sum()
        })
        .unwrap_or(0)
}

fn bench_case(label: &str, tmp: &Path, pur: &Path, images: usize, image_bytes: u64) {
    let pur_size = fs::metadata(pur).unwrap().len();
    println!("\n== {label}: {images} images, image bytes {image_bytes} ({:.1} MiB), .pur {pur_size} bytes ({:.1} MiB)",
        image_bytes as f64 / 1048576., pur_size as f64 / 1048576.);
    let lib = tmp.join(format!("lib-{label}"));
    fs::create_dir_all(&lib).unwrap();
    // Import: 1 warm-up + 3 timed runs, each into a fresh board (old one deleted, untimed).
    let mut totals = Vec::new();
    let mut keep = String::new();
    for run in 0..4 {
        let (id, t, items) = import(&lib, pur);
        let board_dir = lib.join("boards").join(&id);
        println!(
            "import run {run}{}: total {:.0} ms (read {:.0}, prepare {:.0}, blob writes {:.0}, commit+open+fit {:.0}); {items} items; board on disk {:.1} MiB",
            if run == 0 { " (warm-up)" } else { "" },
            ms(t.total), ms(t.read), ms(t.prepare), ms(t.blobs), ms(t.commit_open),
            dir_size(&board_dir) as f64 / 1048576.,
        );
        if run > 0 {
            totals.push(ms(t.total));
        }
        if run < 3 {
            fs::remove_dir_all(&board_dir).unwrap();
        } else {
            keep = id;
        }
    }
    let (med, lo, hi) = stats(totals);
    println!("RESULT {label} import: median {med:.0} ms, min {lo:.0}, max {hi:.0}");
    // Reopen the last imported board from disk.
    let doc = fs::metadata(lib.join("boards").join(&keep).join("doc.loro")).unwrap().len();
    println!("doc.loro {doc} bytes");
    let mut times = Vec::new();
    for run in 0..4 {
        let (t, items) = reopen(&lib, &keep);
        println!("reopen run {run}{}: {:.1} ms; {items} items", if run == 0 { " (warm-up)" } else { "" }, ms(t));
        if run > 0 {
            times.push(ms(t));
        }
    }
    let (med, lo, hi) = stats(times);
    println!("RESULT {label} reopen: median {med:.1} ms, min {lo:.1}, max {hi:.1}");
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("miref-open-bench-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore]
fn open_bench_1000_images() {
    let count: usize = std::env::var("BENCH_IMAGES").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
    let tmp = temp_dir("gen");
    let g0 = Instant::now();
    let (pur, total) = gen_pur(&tmp, count);
    println!("generated {count} JPEGs ({total} bytes) + .pur in {:.1} s", g0.elapsed().as_secs_f64());
    let result = std::panic::catch_unwind(|| bench_case(&format!("gen{count}"), &tmp, &pur, count, total));
    fs::remove_dir_all(&tmp).unwrap();
    result.unwrap();
}

#[test]
#[ignore]
fn open_bench_fixture_9682() {
    if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682.pur is not in this checkout"); return; }
    let pur = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/9682.pur");
    let source = ref_pur::read_bytes(&fs::read(&pur).unwrap()).unwrap();
    let image_bytes: u64 = source.images.iter().map(|i| i.bytes.len() as u64).sum();
    println!("9682.pur: {} images, {} notes", source.images.len(), source.texts.len());
    let tmp = temp_dir("9682");
    let n = source.images.len();
    drop(source);
    let result = std::panic::catch_unwind(|| bench_case("9682", &tmp, &pur, n, image_bytes));
    fs::remove_dir_all(&tmp).unwrap();
    result.unwrap();
}

/// Leaves a library with one imported board in `BENCH_LIB_DIR` for the desktop paint bench
/// (`MIREF_HOME=<dir> MIREF_TIMING=1 miref-gpui <board-id>`). Imports `BENCH_PUR` if set, else
/// generates `BENCH_IMAGES` (default 1000) distinct JPEGs. Prints `BOARD <id>`; the caller deletes the dir.
#[test]
#[ignore]
fn make_paint_bench_library() {
    let Some(lib) = std::env::var_os("BENCH_LIB_DIR").map(PathBuf::from) else { return };
    fs::create_dir_all(&lib).unwrap();
    let (pur, tmp) = match std::env::var_os("BENCH_PUR") {
        Some(p) => (PathBuf::from(p), None),
        None => {
            let count: usize = std::env::var("BENCH_IMAGES").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
            let tmp = temp_dir("paint");
            let (pur, total) = gen_pur(&tmp, count);
            println!("generated {count} JPEGs ({:.1} MiB)", total as f64 / 1048576.);
            (pur, Some(tmp))
        }
    };
    let (id, _, items) = import(&lib, &pur);
    if let Some(tmp) = tmp { fs::remove_dir_all(tmp).unwrap(); }
    println!("BOARD {id} items {items} on disk {:.1} MiB", dir_size(&lib.join("boards").join(&id)) as f64 / 1048576.);
}

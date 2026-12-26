//! Off-UI-thread media preparation for drops, pastes and fetches: `ref_core::drop::resolve_drop`
//! already sniffed and hashed the files; this publishes each content-addressed blob (reusing a
//! complete copy, repairing a partial one) and computes the perceptual hash, so the core applies the
//! result without a second decode, hash, or fsync on the UI thread.
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use ref_core::Store;
use ref_core::drop::{DropFile, ResolvedMedia};
use ref_core::library::{self, PrimedMedia};

static CPU_ALLOCATION_PCT: AtomicU8 = AtomicU8::new(100);

/// Converts `cpuAllocationPct` (`10..=100`) into an active media-prep worker cap in `1..=max_workers`.
pub fn worker_limit_for_pct(max_workers: usize, cpu_pct: u8) -> usize {
    let max_workers = max_workers.max(1);
    let pct = usize::from(cpu_pct.clamp(10, 100));
    ((max_workers * pct) / 100).clamp(1, max_workers)
}

fn available_workers() -> usize {
    std::thread::available_parallelism().map_or(4, usize::from).clamp(1, 32)
}

/// Active-worker concurrency gate backed by `AtomicUsize` limit + active counters.
pub(crate) struct WorkerGate {
    limit: AtomicUsize,
    active: AtomicUsize,
    wait: (Mutex<()>, Condvar),
}

pub(crate) struct WorkerSlot<'a> {
    gate: &'a WorkerGate,
}

impl Drop for WorkerSlot<'_> {
    fn drop(&mut self) {
        let _guard = self.gate.wait.0.lock().unwrap_or_else(|e| e.into_inner());
        self.gate.active.fetch_sub(1, Ordering::AcqRel);
        drop(_guard);
        self.gate.wait.1.notify_one();
    }
}

impl WorkerGate {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(limit.max(1)),
            active: AtomicUsize::new(0),
            wait: (Mutex::new(()), Condvar::new()),
        }
    }

    pub(crate) fn set_limit(&self, limit: usize) {
        self.limit.store(limit.max(1), Ordering::Release);
        let _guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
        drop(_guard);
        self.wait.1.notify_all();
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit.load(Ordering::Acquire).max(1)
    }

    pub(crate) fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn acquire(&self) -> WorkerSlot<'_> {
        let mut guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
        while self.active.load(Ordering::Acquire) >= self.limit.load(Ordering::Acquire).max(1) {
            guard = self.wait.1.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        self.active.fetch_add(1, Ordering::AcqRel);
        drop(guard);
        WorkerSlot { gate: self }
    }
}

static GLOBAL_GATE: OnceLock<WorkerGate> = OnceLock::new();

fn global_gate() -> &'static WorkerGate {
    GLOBAL_GATE.get_or_init(|| {
        let limit = worker_limit_for_pct(available_workers(), CPU_ALLOCATION_PCT.load(Ordering::Relaxed));
        WorkerGate::new(limit)
    })
}

/// Updates the `AtomicUsize` concurrency cap for off-thread drop/fetch media preparation.
#[allow(dead_code)]
pub fn set_cpu_allocation_pct(pct: u8) {
    let clamped = pct.clamp(10, 100);
    CPU_ALLOCATION_PCT.store(clamped, Ordering::Relaxed);
    let limit = worker_limit_for_pct(available_workers(), clamped);
    global_gate().set_limit(limit);
}

#[allow(dead_code)]
pub fn cpu_allocation_pct() -> u8 {
    CPU_ALLOCATION_PCT.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn worker_limit() -> usize {
    global_gate().limit()
}

#[allow(dead_code)]
pub fn active_workers() -> usize {
    global_gate().active()
}

/// Blobs stored for a drop, ready for `Event::DropResolved`.
#[derive(Debug, Default)]
pub struct PreparedDrop {
    /// Metadata to register with `Core::prime_media` before the event.
    pub primed: Vec<PrimedMedia>,
    /// Entry indices (of the resolved drop) whose file could not be stored; the caller removes those
    /// slots, highest index first, so no item refers to a missing blob.
    pub failed: Vec<usize>,
    /// Files that could not be stored (shown as toasts).
    pub errors: Vec<String>,
}

/// Fetched bytes the core can place without sniffing, hashing or writing them again.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedFetch {
    /// Content hash of the stored blob.
    pub hash: String,
    /// Metadata to register with `Core::prime_media` before `Event::FilePrepared`.
    pub media: PrimedMedia,
}

/// Publish `bytes` under `board`'s content-addressed blob path, reusing a complete copy and replacing a
/// partial one. Returns whether a write happened.
pub fn publish_blob(store: &dyn Store, board: &str, hash: &str, bytes: &[u8]) -> std::io::Result<bool> {
    let path = library::blob_path(Some(board), hash)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid blob path"))?;
    store.publish_blob(&path, bytes)
}

/// The perceptual hash of an image blob, `None` for video and for flat images without contrast.
fn dhash_for(mime: &str, bytes: &[u8]) -> Option<u64> {
    library::is_supported_image_mime(mime).then(|| ref_core::dedup::dhash_from_bytes(bytes)).flatten()
}

/// Large pictures are packed one at a time: each needs a few hundred megabytes while it runs.
static LARGE_PACK: Mutex<()> = Mutex::new(());

fn pack(bytes: &[u8]) -> Option<Vec<u8>> {
    let _slot = global_gate().acquire();
    let _large = (bytes.len() > 4 << 20).then(|| LARGE_PACK.lock().unwrap_or_else(|e| e.into_inner()));
    ref_core::pack::pack(bytes)
}

/// Make added PNG pictures smaller without loss (`ref_core::pack`), as many at a time as the worker gate lets run.
pub fn pack_drop(resolved: &mut ref_core::drop::ResolvedDrop) {
    let entries: Vec<_> = resolved.entries.iter_mut()
        .filter(|entry| matches!(entry, ref_core::drop::ResolvedEntry::Media { mime, .. } if mime == "image/png")).collect();
    let queue = Mutex::new(entries.into_iter());
    std::thread::scope(|scope| {
        for _ in 0..worker_limit().min(8) {
            scope.spawn(|| loop {
                let Some(entry) = queue.lock().unwrap_or_else(|e| e.into_inner()).next() else { break };
                let ref_core::drop::ResolvedEntry::Media { file, hash, mime, .. } = entry else { continue };
                if let Some(packed) = pack(&file.bytes) {
                    *hash = blake3::hash(&packed).to_hex().to_string();
                    *mime = ref_pur::probe::KYOMI.into();
                    file.bytes = packed;
                }
            });
        }
    });
}

/// The owner asked for PNG files in "Reduce imported image size".
pub fn keeps_png(optimize: Option<&ref_core::library::AutoOptimize>) -> bool {
    optimize.is_some_and(|o| o.format == ref_core::export::FileFormat::Png || !o.rules.is_empty())
}

/// Store every resolved media file (in the drop's own order) and report which entries failed.
pub fn prepare_drop(store: &dyn Store, board: &str, media: Vec<(usize, ResolvedMedia)>) -> PreparedDrop {
    let mut out = PreparedDrop::default();
    for (index, ResolvedMedia { file: DropFile { bytes, .. }, hash, mime, width, height }) in media {
        let _slot = global_gate().acquire();
        if let Err(err) = publish_blob(store, board, &hash, &bytes) {
            out.failed.push(index);
            out.errors.push(ref_core::i18n::trf("Could not save file: {error}", &[("error", &err.to_string())]));
            continue;
        }
        // Primed before placement, so the core's duplicate check sees the perceptual hash and the
        // stored asset keeps it (the UI thread never decodes the image).
        let dhash = dhash_for(&mime, &bytes);
        let animated = library::is_animated(&mime, &bytes);
        out.primed.push(PrimedMedia { hash, mime, width, height, size: bytes.len() as u64, dhash, animated });
    }
    out
}

/// Small copies of stored originals, one worker slot each. A picture that cannot be read is left out.
pub fn make_small(store: &crate::store::FileStore, job: &ref_core::small::Job) -> Vec<ref_core::small::Made> {
    let make = |asset: &String| {
        let _slot = global_gate().acquire();
        ref_core::small::make_stored(store, &job.board, asset)
    };
    // Two at a time: this runs behind whatever the person does.
    let half = job.assets.len().div_ceil(2).max(1);
    std::thread::scope(|scope| {
        let runs: Vec<_> = job.assets.chunks(half)
            .map(|part| scope.spawn(move || part.iter().filter_map(make).collect::<Vec<_>>())).collect();
        runs.into_iter().flat_map(|run| run.join().unwrap_or_default()).collect()
    })
}

/// Publish downloaded bytes when they are supported media and prime their metadata, so the core places
/// them as `Event::FilePrepared`. `None` means the bytes are not media it can take this way (an HTML
/// page, an unsupported container): the shell then sends the plain `Event::File`.
pub fn prepare_fetched(
    store: &dyn Store,
    board: &str,
    bytes: &[u8],
    optimize: Option<&ref_core::library::AutoOptimize>,
) -> Option<PreparedFetch> {
    let optimized = optimize.and_then(|opts| {
        let _slot = global_gate().acquire();
        library::optimize_import("", bytes, opts)
    });
    let bytes = optimized.as_ref().map_or(bytes, |(_, b)| b.as_slice());
    let packed = if keeps_png(optimize) { None } else { pack(bytes) };
    let bytes = packed.as_deref().unwrap_or(bytes);
    let _slot = global_gate().acquire();
    // A malformed header is never published: the core refuses the plain file instead.
    let (mime, width, height) = library::probe_media(bytes)?;
    if !library::is_supported_media_mime(&mime) {
        return None;
    }
    let hash = blake3::hash(bytes).to_hex().to_string();
    publish_blob(store, board, &hash, bytes).ok()?;
    let dhash = dhash_for(&mime, bytes);
    let animated = library::is_animated(&mime, bytes);
    Some(PreparedFetch {
        media: PrimedMedia { hash: hash.clone(), mime, width, height, size: bytes.len() as u64, dhash, animated },
        hash,
    })
}

/// Prepare linked-image previews under the shared media-prep worker gate (honouring
/// `cpuAllocationPct` and `cancel`). Returns `None` if cancelled.
pub(crate) fn prepare_links(
    job: &ref_core::linked_images::ImportJob,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<ref_core::linked_images::ImportDone> {
    ref_core::linked_images::import::prepare_links_job(
        job,
        || cancel.load(Ordering::Relaxed),
        || global_gate().acquire(),
    )
}

/// Whether downloaded bytes may be published for the fetch named `purpose`. A PureRef clipboard
/// download must be an image (never video) of the size PureRef recorded; anything else is sent to
/// the core unpublished, which rejects it before it reaches the board's asset index.
pub fn may_prepare_fetch(purpose: &str, bytes: &[u8]) -> bool {
    let Some(expected) = ref_core::media::pureref_fetch_expectation(purpose) else { return true };
    let Some((mime, width, height)) = library::probe_media(bytes) else { return false };
    library::is_supported_image_mime(&mime)
        && expected.is_none_or(|(w, h)| f64::from(w) == width && f64::from(h) == height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::FileStore;
    use ref_core::drop::{DropItem, DropPayload, ResolvedEntry};

    /// A native store that reports each blob publish and whether it had to write.
    struct CountingStore {
        inner: FileStore,
        publishes: std::cell::Cell<usize>,
        writes: std::cell::Cell<usize>,
    }

    impl CountingStore {
        fn new(root: std::path::PathBuf) -> Self {
            Self { inner: FileStore::with_root(root), publishes: std::cell::Cell::new(0), writes: std::cell::Cell::new(0) }
        }
    }

    impl Store for CountingStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.inner.read(name) }
        fn exists(&self, name: &str) -> bool { self.inner.exists(name) }
        fn size(&self, name: &str) -> Option<u64> { self.inner.size(name) }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> { self.inner.write(name, bytes) }
        fn publish_blob(&self, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
            self.publishes.set(self.publishes.get() + 1);
            let written = self.inner.publish_blob(name, bytes)?;
            if written {
                self.writes.set(self.writes.get() + 1);
            }
            Ok(written)
        }
    }

    fn png(color: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 8, 6);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let pixels: Vec<u8> = (0..8 * 6).flat_map(|_| [color, 9, 9, 255]).collect();
        enc.write_header().unwrap().write_image_data(&pixels).unwrap();
        out
    }

    fn payload(files: Vec<DropFile>) -> DropPayload {
        DropPayload { items: vec![DropItem { local_files: files, ..Default::default() }], ..Default::default() }
    }

    /// Heavy enough to be packed: noise in the low bits, stored without any PNG filter.
    fn heavy_png(tint: u8) -> Vec<u8> {
        let mut seed = 7u32;
        let pixels: Vec<u8> = (0..300 * 200u32).flat_map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = (seed >> 29) as u8;
            [(i % 300 / 2) as u8 + n, (i / 300) as u8 + n, tint + n, 255]
        }).collect();
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 300, 200);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(png::Filter::NoFilter);
        enc.write_header().unwrap().write_image_data(&pixels).unwrap();
        out
    }

    #[test]
    fn dropped_and_fetched_pngs_are_stored_packed_under_their_png_name() {
        let dir = tempfile::tempdir().unwrap();
        board_folder(dir.path());
        let store = CountingStore::new(dir.path().to_owned());
        let files: Vec<_> = (0..5).map(|i| DropFile { name: format!("{i}.png"), bytes: heavy_png(i * 20) })
            .chain([DropFile { name: "small.png".into(), bytes: png(1) }]).collect();
        let pixels: Vec<_> = files.iter().map(|f| image::load_from_memory(&f.bytes).unwrap().into_rgba8()).collect();
        let first = files[0].bytes.clone();
        let mut resolved = ref_core::drop::resolve_drop(payload(files), 1 << 24);
        pack_drop(&mut resolved);
        let prepared = prepare_drop(&store, "bd", resolved.take_media());
        assert!(prepared.failed.is_empty());
        let mimes: Vec<_> = prepared.primed.iter().map(|p| p.mime.as_str()).collect();
        let packed = ref_pur::probe::KYOMI;
        assert_eq!(mimes, [packed, packed, packed, packed, packed, "image/png"]);
        for (media, pixels) in prepared.primed.iter().zip(&pixels) {
            let stored = store.read(&library::blob_path(Some("bd"), &media.hash).unwrap()).unwrap();
            assert_eq!(blake3::hash(&stored).to_hex().as_str(), media.hash);
            assert_eq!(&ref_pur::probe::load(&stored).unwrap().into_rgba8(), pixels);
        }
        assert!(matches!(&resolved.entries[0], ref_core::drop::ResolvedEntry::MediaPrimed { name, .. } if name == "0.png"));
        let fetched = prepare_fetched(&store, "bd", &first, None).unwrap();
        assert_eq!((fetched.hash.as_str(), fetched.media.mime.as_str()), (prepared.primed[0].hash.as_str(), packed));
    }

    /// Board `bd`'s folder exists before any of its blobs do: the library writes `doc.loro` when it
    /// creates a board, and a worker only ever stores blobs for a board it opened.
    fn board_folder(root: &std::path::Path) {
        std::fs::create_dir_all(root.join("boards/bd")).unwrap();
        std::fs::write(root.join("boards/bd/doc.loro"), b"doc").unwrap();
    }

    #[test]
    fn a_complete_blob_is_reused_without_rewriting_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = CountingStore::new(dir.path().to_owned());
        let (a, b) = (png(1), png(2));
        let mut resolved = ref_core::drop::resolve_drop(
            payload(vec![DropFile { name: "a.png".into(), bytes: a.clone() }, DropFile { name: "b.png".into(), bytes: b }]),
            1 << 20,
        );
        let media = resolved.take_media();
        // `a` is already stored (a retry of the same drop, or a desktop worker that won the race).
        let a_path = library::blob_path(Some("bd"), &media[0].1.hash).unwrap();
        store.write(&a_path, &a).unwrap();

        let prepared = prepare_drop(&store, "bd", media);
        assert!(prepared.errors.is_empty() && prepared.failed.is_empty());
        assert_eq!(store.publishes.get(), 2, "the store decides reuse for every file");
        assert_eq!(store.writes.get(), 1, "only the file that was missing is written");
        assert_eq!(prepared.primed.len(), 2);
        // Each stored file takes the slot its raw bytes held, so the drop's order is unchanged.
        assert_eq!(
            resolved.entries.iter().map(|e| match e { ResolvedEntry::MediaPrimed { name, .. } => name.as_str(), _ => "" }).collect::<Vec<_>>(),
            ["a.png", "b.png"],
        );
        assert_eq!(store.read(&a_path).unwrap(), a);
        assert_eq!(prepared.primed[0].size, a.len() as u64);
    }

    #[test]
    fn a_truncated_blob_is_repaired_before_it_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = CountingStore::new(dir.path().to_owned());
        let bytes = png(7);
        let mut resolved = ref_core::drop::resolve_drop(
            payload(vec![DropFile { name: "a.png".into(), bytes: bytes.clone() }]),
            1 << 20,
        );
        let media = resolved.take_media();
        // A first copy ran out of space: the path exists but holds half the file.
        let path = library::blob_path(Some("bd"), &media[0].1.hash).unwrap();
        store.write(&path, &bytes[..bytes.len() / 2]).unwrap();

        let prepared = prepare_drop(&store, "bd", media);
        assert!(prepared.errors.is_empty());
        assert_eq!(store.writes.get(), 1, "the partial file is replaced");
        assert_eq!(store.read(&path).unwrap(), bytes);
        assert_eq!(store.size(&path), Some(bytes.len() as u64));
    }

    #[test]
    fn prepare_drop_primes_the_perceptual_hash_of_images() {
        let dir = tempfile::tempdir().unwrap();
        board_folder(dir.path());
        let store = CountingStore::new(dir.path().to_owned());
        let bytes = png(9);
        let mut resolved = ref_core::drop::resolve_drop(
            payload(vec![DropFile { name: "a.png".into(), bytes: bytes.clone() }]),
            1 << 20,
        );
        let media = resolved.take_media();
        let prepared = prepare_drop(&store, "bd", media);
        assert_eq!(prepared.primed[0].dhash, ref_core::dedup::dhash_from_bytes(&bytes));
    }

    #[test]
    fn a_file_that_cannot_be_stored_is_reported_and_its_entry_dropped() {
        struct RefusingStore;
        impl Store for RefusingStore {
            fn read(&self, _: &str) -> Option<Vec<u8>> { None }
            fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("disk full"))
            }
            fn publish_blob(&self, _: &str, _: &[u8]) -> std::io::Result<bool> {
                Err(std::io::Error::other("disk full"))
            }
        }
        let mut resolved = ref_core::drop::resolve_drop(
            payload(vec![DropFile { name: "a.png".into(), bytes: png(4) }]),
            1 << 20,
        );
        let prepared = prepare_drop(&RefusingStore, "bd", resolved.take_media());
        assert_eq!(prepared.failed, [0], "the caller drops this entry before applying the drop");
        assert_eq!(prepared.errors.len(), 1);
        assert!(prepared.errors[0].contains("disk full"), "{:?}", prepared.errors);
        assert!(prepared.primed.is_empty());
    }

    /// Measurement, not a check: UI-thread time of a 10-image drop, old path vs prepared path.
    /// `cargo test --release ... drop_ui_thread_time -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn drop_ui_thread_time_before_and_after() {
        use ref_core::{Core, Event};
        let noisy = |seed: u32| {
            let (w, h) = (1600u32, 1200u32);
            let mut s = seed.wrapping_mul(2654435761).max(1);
            let pixels: Vec<u8> = (0..w * h * 4)
                .map(|_| {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    (s >> 24) as u8
                })
                .collect();
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.write_header().unwrap().write_image_data(&pixels).unwrap();
            out
        };
        let new_core = || {
            let dir = tempfile::tempdir().unwrap();
            let store = FileStore::with_root(dir.path().to_owned());
            let mut core = Core::new(Box::new(store), 1);
            ref_core::fixtures::open_board(&mut core);
            (dir, core)
        };
        let state = |core: &Core| core.ui_state(false, false);

        // Both payloads are built before either timer starts, so the second run is not charged with
        // copying ten encoded images.
        let files: Vec<DropFile> = (1..=10).map(|n| DropFile { name: format!("{n}.png"), bytes: noisy(n) }).collect();
        let prepared_files = files.clone();

        let (_d1, mut before) = new_core();
        let st = state(&before);
        let t = std::time::Instant::now();
        let _ = before.dispatch(Event::Drop(payload(files)), &st);
        let before_ms = t.elapsed().as_secs_f64() * 1e3;

        let (d2, mut after) = new_core();
        let board = after.board_id().unwrap().to_owned();
        let store = FileStore::with_root(d2.path().to_owned());
        let mut resolved = ref_core::drop::resolve_drop(payload(prepared_files), 1 << 30);
        let media = resolved.take_media();
        let prepared = prepare_drop(&store, &board, media);
        let st = state(&after);
        let t = std::time::Instant::now();
        for m in prepared.primed {
            after.prime_media(m);
        }
        let _ = after.dispatch(
            Event::DropResolved(ref_core::drop::ResolvedDrop { board: Some(board), ..resolved }),
            &st,
        );
        let after_ms = t.elapsed().as_secs_f64() * 1e3;
        println!("UI thread, 10 x 1600x1200 PNG: before {before_ms:.1} ms, after {after_ms:.1} ms");
    }

    #[test]
    fn prepare_fetched_stores_media_and_skips_other_bytes() {
        let dir = tempfile::tempdir().unwrap();
        board_folder(dir.path());
        let store = FileStore::with_root(dir.path().to_owned());
        let bytes = png(3);
        let prepared = prepare_fetched(&store, "bd", &bytes, None).unwrap();
        assert_eq!(prepared.hash, blake3::hash(&bytes).to_hex().to_string());
        assert_eq!(prepared.media.dhash, ref_core::dedup::dhash_from_bytes(&bytes));
        assert!(store.exists(&library::blob_path(Some("bd"), &prepared.hash).unwrap()));
        assert!(prepare_fetched(&store, "bd", b"<html>not media</html>", None).is_none());
    }

    #[test]
    fn pureref_fetches_are_prepared_only_as_images_of_the_recorded_size() {
        let purpose = format!("{}7:8x6", ref_core::media::PUREREF_FETCH_PREFIX);
        assert!(may_prepare_fetch(&purpose, &png(1)));
        assert!(!may_prepare_fetch(&format!("{}7:9x6", ref_core::media::PUREREF_FETCH_PREFIX), &png(1)));
        assert!(!may_prepare_fetch(&purpose, b"\x00\x00\x00\x18ftypmp42 not an image"));
        assert!(may_prepare_fetch("media-url:3", b"anything"), "other fetches are unchanged");
    }

    #[test]
    fn worker_gate_caps_concurrent_media_prep_and_unblocks_when_raised() {
        use std::sync::Arc;
        use std::time::Duration;

        assert_eq!(worker_limit_for_pct(8, 100), 8);
        assert_eq!(worker_limit_for_pct(8, 25), 2);
        assert_eq!(worker_limit_for_pct(8, 10), 1);

        let gate = Arc::new(WorkerGate::new(1));
        #[derive(Default)]
        struct State {
            in_flight: usize,
            peak: usize,
            entered: usize,
            release: bool,
        }
        let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let mut handles = Vec::new();
        for _ in 0..3 {
            let gate = gate.clone();
            let state = state.clone();
            handles.push(std::thread::spawn(move || {
                let _slot = gate.acquire();
                let (lock, cv) = &*state;
                let mut s = lock.lock().unwrap();
                s.in_flight += 1;
                s.peak = s.peak.max(s.in_flight);
                s.entered += 1;
                cv.notify_all();
                while !s.release {
                    s = cv.wait_timeout(s, Duration::from_secs(5)).unwrap().0;
                }
                s.in_flight -= 1;
                cv.notify_all();
            }));
        }

        {
            let (lock, cv) = &*state;
            let mut s = lock.lock().unwrap();
            while s.entered < 1 {
                s = cv.wait(s).unwrap();
            }
            assert_eq!(s.in_flight, 1);
            assert_eq!(gate.active(), 1);
            // Raise limit to 2 while thread 1 holds its slot; thread 2 enters, thread 3 stays gated.
            drop(s);
            gate.set_limit(2);
            let mut s = lock.lock().unwrap();
            while s.entered < 2 {
                s = cv.wait(s).unwrap();
            }
            assert_eq!(s.in_flight, 2);
            assert_eq!(s.peak, 2);
            s.release = true;
            cv.notify_all();
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(gate.active(), 0);
        assert_eq!(state.0.lock().unwrap().peak, 2);
    }
}

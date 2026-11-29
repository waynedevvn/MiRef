//! CPU-side glyph atlas store, background field generation workers, and per-node quad cache.
//!
//! No GPU dependency: `Gpu` drains `take_uploads()` into page textures and draws `NodeRun` quads.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ref_text::atlas::{Atlas, AtlasStats, Lookup, PageKind, Place, Upload};
use ref_text::emoji::{BitmapCell, BitmapKey, bitmap_candidates};
use ref_text::field::{self, GlyphKey, Made};
use ref_text::quads::{GlyphVertex, RunGlyph, quad, run_glyphs};
use ref_text::{Face, Style};

use crate::mailbox::Mailbox;
use crate::protocol::TextRun;

const ATLAS_PAGES: usize = 8;
const INLINE_GLYPH_MS: u64 = 2;
const GLYPH_THREADS: usize = 2;

#[cfg(test)]
static LIVE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodeRun {
    pub color: u32,
    pub origin: [f32; 2],
    pub spans: Vec<GlyphSpan>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GlyphSpan {
    pub kind: PageKind,
    pub page: u16,
    pub vertices: Vec<GlyphVertex>,
}

struct BitmapUse {
    face: Arc<Face>,
    target: Option<BitmapKey>,
    active: Option<(BitmapKey, Place)>,
}

struct CachedNode {
    revision: u64,
    epoch: u64,
    keys: HashSet<GlyphKey>,
    bitmaps: HashMap<(GlyphKey, u32), BitmapUse>,
    scale: f32,
    runs: Vec<NodeRun>,
    complete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum JobKey {
    Field(GlyphKey),
    Bitmap(BitmapKey),
}

enum JobResult {
    Field(Made),
    Bitmap(Option<BitmapCell>),
}

struct Job {
    key: JobKey,
    face: Arc<Face>,
    generation: u64,
}

struct Done {
    key: JobKey,
    made: JobResult,
    generation: u64,
}

#[derive(Default)]
struct Work {
    queue: VecDeque<Job>,
    stopped: bool,
}

struct Workers {
    shared: Arc<(Mutex<Work>, Condvar)>,
    rx: mpsc::Receiver<Done>,
    threads: Vec<JoinHandle<()>>,
}

impl Workers {
    fn new(wake: Arc<Mailbox>) -> Self {
        let shared = Arc::new((Mutex::new(Work::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel::<Done>();
        let mut threads = Vec::with_capacity(GLYPH_THREADS);
        for index in 0..GLYPH_THREADS {
            let shared = shared.clone();
            let tx = tx.clone();
            let wake = wake.clone();
            threads.push(
                std::thread::Builder::new()
                    .name(format!("ref-canvas-glyph-{index}"))
                    .spawn(move || {
                        #[cfg(test)]
                        struct WorkerGuard;
                        #[cfg(test)]
                        impl Drop for WorkerGuard {
                            fn drop(&mut self) {
                                LIVE_WORKERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                        #[cfg(test)]
                        let _guard = {
                            LIVE_WORKERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            WorkerGuard
                        };

                        loop {
                            let job = {
                                let (lock, ready) = &*shared;
                                let mut work = lock.lock().unwrap_or_else(|e| e.into_inner());
                                while !work.stopped && work.queue.is_empty() {
                                    work = ready.wait(work).unwrap_or_else(|e| e.into_inner());
                                }
                                if work.stopped {
                                    break;
                                }
                                work.queue.pop_front().unwrap()
                            };
                            let made = match job.key {
                                JobKey::Field(key) => JobResult::Field(field::generate(&job.face, key.glyph)),
                                JobKey::Bitmap(key) => JobResult::Bitmap(
                                    bitmap_candidates(&job.face, key.glyph.glyph, 0.)
                                        .find(|candidate| candidate.key == key)
                                        .and_then(|candidate| candidate.decode()),
                                ),
                            };
                            if shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped {
                                break;
                            }
                            if tx.send(Done { key: job.key, made, generation: job.generation }).is_err() {
                                break;
                            }
                            wake.wake();
                        }
                    })
                    .expect("create glyph worker"),
            );
        }
        Self { shared, rx, threads }
    }

    fn enqueue_batch(&self, jobs: Vec<Job>) {
        let mut work = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        work.queue.extend(jobs);
        self.shared.1.notify_all();
    }

    fn clear_and_drain(&self) {
        {
            let mut work = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            work.queue.clear();
        }
        while self.rx.try_recv().is_ok() {}
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        {
            let mut work = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            work.stopped = true;
            work.queue.clear();
        }
        self.shared.1.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn run_style(run: &TextRun) -> Style {
    Style {
        family: run.family.clone(),
        size: f64::from(run.size),
        weight: run.weight,
        italic: run.italic,
        spacing: f64::from(run.spacing),
    }
}

#[allow(dead_code)]
pub(crate) struct Glyphs {
    atlas: Atlas,
    epoch: u64,
    nodes: HashMap<u32, CachedNode>,
    live: HashSet<GlyphKey>,
    live_bitmaps: HashSet<BitmapKey>,
    workers: Option<Workers>,
    in_flight: HashSet<JobKey>,
    generation: u64,
    inline_budget: Duration,
    inline_spent: Duration,
    #[cfg(test)]
    builds: u64,
}

#[allow(dead_code)]
impl Glyphs {
    /// Creates a glyph store. `wake: None` runs synchronously (all missing glyphs generated inline)
    /// for offscreen export and tests; `Some(mailbox)` spawns `GLYPH_THREADS` background workers.
    pub fn new(wake: Option<Arc<Mailbox>>) -> Self {
        Self::with_budget(wake, Duration::from_millis(INLINE_GLYPH_MS))
    }

    pub(crate) fn with_budget(wake: Option<Arc<Mailbox>>, inline_budget: Duration) -> Self {
        let atlas = Atlas::new(ATLAS_PAGES);
        let epoch = atlas.epoch();
        Self {
            atlas,
            epoch,
            nodes: HashMap::new(),
            live: HashSet::new(),
            live_bitmaps: HashSet::new(),
            workers: wake.map(Workers::new),
            in_flight: HashSet::new(),
            generation: 0,
            inline_budget,
            inline_spent: Duration::ZERO,
            #[cfg(test)]
            builds: 0,
        }
    }

    /// Reconciles with a `font_epoch()` change inside `Atlas`, dropping stale caches and jobs.
    /// Returns `true` when the epoch changed.
    fn sync_epoch(&mut self) -> bool {
        let current = self.atlas.epoch();
        if current != self.epoch {
            self.epoch = current;
            self.generation = self.generation.wrapping_add(1);
            self.nodes.clear();
            self.live.clear();
            self.live_bitmaps.clear();
            self.in_flight.clear();
            self.inline_spent = Duration::ZERO;
            if let Some(workers) = &self.workers {
                workers.clear_and_drain();
            }
            // Apply any pending font-epoch clear inside Atlas immediately so stale uploads vanish.
            self.atlas.set_live(HashSet::new());
            self.atlas.set_live_bitmaps(HashSet::new());
            return true;
        }
        false
    }

    /// Current atlas epoch, immediately reflecting any `ref_text::add_font` call.
    pub fn epoch(&self) -> u64 {
        self.atlas.epoch()
    }

    /// Drops cached nodes not matching `keep(id, revision)`, syncs `Atlas::live` to surviving
    /// nodes' keys, and resets the per-rebuild inline budget before new inserts run.
    /// Returns `true` if a `font_epoch()` change was applied.
    pub fn begin_rebuild<F>(&mut self, mut keep: F) -> bool
    where
        F: FnMut(u32, u64) -> bool,
    {
        let epoch_changed = self.sync_epoch();
        self.nodes.retain(|&id, cached| keep(id, cached.revision));
        self.publish_live();
        self.inline_spent = Duration::ZERO;
        epoch_changed
    }

    fn mark_live(&mut self, keys: &HashSet<GlyphKey>) {
        for &key in keys {
            if self.live.insert(key) {
                self.atlas.protect_glyph(key);
            }
        }
    }

    fn mark_bitmap_live(&mut self, key: BitmapKey) {
        if self.live_bitmaps.insert(key) {
            self.atlas.protect_bitmap(key);
        }
    }

    fn publish_live(&mut self) {
        self.live = self.nodes.values().flat_map(|node| node.keys.iter().copied()).collect();
        self.live_bitmaps = self.nodes.values().flat_map(|node| node.bitmaps.values()).flat_map(|bitmap| {
            bitmap.target.into_iter().chain(bitmap.active.map(|(key, _)| key))
        }).collect();
        self.atlas.set_live(self.live.clone());
        self.atlas.set_live_bitmaps(self.live_bitmaps.clone());
    }

    /// Rebuild on a settled scale change only when an eligible strike changed.
    pub fn retarget_needed(&mut self, mut scale_for: impl FnMut(u32) -> Option<f32>) -> bool {
        if self.live_bitmaps.is_empty() { return false; }
        let mut changed = false;
        for (&id, node) in &mut self.nodes {
            if node.bitmaps.is_empty() { continue; }
            let Some(scale) = scale_for(id) else { continue; };
            if node.scale == scale { continue; }
            if node.bitmaps.iter().any(|(&(glyph, size), bitmap)| {
                let target = bitmap_candidates(&bitmap.face, glyph.glyph, f32::from_bits(size) * scale)
                    .find(|candidate| self.atlas.lookup_bitmap(candidate.key) != Lookup::Empty)
                    .map(|candidate| candidate.key);
                target != bitmap.target
            }) {
                changed = true;
            } else {
                node.scale = scale;
            }
        }
        changed
    }

    pub fn synchronous(&self) -> bool {
        self.workers.is_none()
    }

    fn can_generate(&self, key: JobKey) -> bool {
        self.synchronous() || (!self.in_flight.contains(&key) && self.inline_spent < self.inline_budget)
    }

    fn queue(&mut self, key: JobKey, face: &Arc<Face>, jobs: &mut Vec<Job>) {
        if self.in_flight.insert(key) {
            jobs.push(Job { key, face: face.clone(), generation: self.generation });
        }
    }

    fn bitmap(
        &mut self,
        glyph: &RunGlyph,
        ppem: f32,
        active: Option<(BitmapKey, Place)>,
        jobs: &mut Vec<Job>,
    ) -> Option<BitmapUse> {
        let mut candidates = bitmap_candidates(&glyph.face, glyph.key.glyph, ppem).peekable();
        candidates.peek()?;
        let mut used = BitmapUse { face: glyph.face.clone(), target: None, active: None };
        for candidate in candidates {
            let key = candidate.key;
            let job = JobKey::Bitmap(key);
            let found = match self.atlas.lookup_bitmap(key) {
                Lookup::Missing if self.can_generate(job) => {
                    let started = Instant::now();
                    let cell = {
                        let _span = crate::timing::frame::span("c.glyph_gen");
                        candidate.decode()
                    };
                    self.inline_spent += started.elapsed();
                    if cell.is_some() { self.mark_bitmap_live(key); }
                    self.atlas.insert_bitmap(key, cell)
                }
                found => found,
            };
            match found {
                Lookup::Ready(place) => {
                    self.mark_bitmap_live(key);
                    used.target = Some(key);
                    used.active = Some((key, place));
                    break;
                }
                Lookup::Missing => {
                    self.mark_bitmap_live(key);
                    self.queue(job, &glyph.face, jobs);
                    used.target = Some(key);
                    used.active = active;
                    break;
                }
                Lookup::Empty => {}
            }
        }
        Some(used)
    }

    fn field(&mut self, glyph: &RunGlyph, jobs: &mut Vec<Job>) -> Lookup {
        let found = self.atlas.lookup(glyph.key);
        if found != Lookup::Missing { return found; }
        let key = JobKey::Field(glyph.key);
        if !self.can_generate(key) {
            self.queue(key, &glyph.face, jobs);
            return Lookup::Missing;
        }
        let started = Instant::now();
        let made = {
            let _span = crate::timing::frame::span("c.glyph_gen");
            field::generate(&glyph.face, glyph.key.glyph)
        };
        self.inline_spent += started.elapsed();
        self.atlas.insert(glyph.key, made)
    }

    /// Reuses quads between revisions and during camera motion. At a settled scale, colour
    /// glyphs choose a strike at the new ppem. The previous placement stays live until
    /// the replacement is ready; missing cells share the inline and worker budgets.
    pub fn node(&mut self, id: u32, revision: u64, runs: &[TextRun], scale: f32, settling: bool) -> &[NodeRun] {
        self.sync_epoch();
        let epoch = self.epoch;
        let retained = self.nodes.get(&id).filter(|node| node.revision == revision && node.epoch == epoch);
        let scale = if settling { retained.map_or(scale, |node| node.scale) } else { scale };
        if let Some(node) = retained {
            if node.complete && (node.bitmaps.is_empty() || scale == node.scale) {
                return &self.nodes[&id].runs;
            }
        }
        let old_bitmaps = self.nodes.remove(&id).filter(|node| node.revision == revision && node.epoch == epoch)
            .map_or_else(HashMap::new, |node| node.bitmaps);
        #[cfg(test)]
        {
            self.builds += 1;
        }

        let mut shaped_runs: Vec<(&TextRun, Vec<RunGlyph>)> = Vec::with_capacity(runs.len());
        let mut keys = HashSet::new();
        for run in runs {
            let style = run_style(run);
            let glyphs = run_glyphs(&run.text, &style);
            for g in &glyphs {
                keys.insert(g.key);
            }
            shaped_runs.push((run, glyphs));
        }
        // Mark all keys (including Missing ones) live before any insert or worker receive so cells
        // of the current rebuild can never evict one another.
        self.mark_live(&keys);

        let mut node_runs = Vec::with_capacity(shaped_runs.len());
        let mut pending_jobs = Vec::new();
        let mut complete = true;
        let mut bitmaps = HashMap::new();

        for (run, glyphs) in shaped_runs {
            let origin = [run.x, run.baseline];
            let mut spans: Vec<GlyphSpan> = Vec::new();
            for g in glyphs {
                let bitmap_id = (g.key, run.size.to_bits());
                let bitmap = bitmaps.entry(bitmap_id).or_insert_with(|| {
                    let active = old_bitmaps.get(&bitmap_id).and_then(|bitmap| bitmap.active);
                    self.bitmap(&g, run.size * scale, active, &mut pending_jobs)
                }).as_ref();
                if let Some(bitmap) = bitmap {
                    complete &= bitmap.target == bitmap.active.map(|(key, _)| key);
                }
                let found = bitmap.and_then(|bitmap| bitmap.active.map(|(_, place)| Lookup::Ready(place)))
                    .unwrap_or_else(|| self.field(&g, &mut pending_jobs));
                let place = match found {
                    Lookup::Ready(place) => place,
                    Lookup::Empty => continue,
                    Lookup::Missing => { complete = false; continue; }
                };
                let verts = quad(&g, &place, run.size, origin);
                if let Some(span) = spans.last_mut().filter(|span| span.kind == place.kind && span.page == place.page) {
                    span.vertices.extend_from_slice(&verts);
                } else {
                    spans.push(GlyphSpan { kind: place.kind, page: place.page, vertices: verts.to_vec() });
                }
            }
            if !spans.is_empty() {
                node_runs.push(NodeRun { color: run.color, origin, spans });
            }
        }

        if !pending_jobs.is_empty() {
            if let Some(workers) = &self.workers {
                workers.enqueue_batch(pending_jobs);
            }
        }

        self.nodes.insert(
            id,
            CachedNode {
                revision, epoch, keys, scale, runs: node_runs, complete,
                bitmaps: bitmaps.into_iter().filter_map(|(key, bitmap)| bitmap.map(|bitmap| (key, bitmap))).collect(),
            },
        );
        &self.nodes[&id].runs
    }

    /// Keeps a temporarily hidden text node's glyph keys in the live set without building quads.
    pub fn touch(&mut self, id: u32, revision: u64, runs: &[TextRun]) {
        self.sync_epoch();
        let epoch = self.epoch;
        if let Some(existing) = self.nodes.get(&id) {
            if existing.revision == revision && existing.epoch == epoch {
                for &key in &existing.keys {
                    if self.live.insert(key) {
                        self.atlas.protect_glyph(key);
                    }
                }
                return;
            }
        }

        let mut keys = HashSet::new();
        for run in runs {
            let style = run_style(run);
            for g in run_glyphs(&run.text, &style) {
                keys.insert(g.key);
            }
        }
        self.mark_live(&keys);
        self.nodes.insert(
            id,
            CachedNode {
                revision, epoch, keys, bitmaps: HashMap::new(), scale: 0., runs: Vec::new(), complete: false,
            },
        );
    }

    /// Inserts all finished worker cells into the atlas; returns `true` if any current cell arrived
    /// or if a `font_epoch()` change reset the atlas.
    pub fn receive(&mut self) -> bool {
        let mut arrived = self.sync_epoch();
        let Some(workers) = &self.workers else {
            return arrived;
        };
        while let Ok(done) = workers.rx.try_recv() {
            if done.generation != self.generation {
                continue;
            }
            self.in_flight.remove(&done.key);
            match (done.key, done.made) {
                (JobKey::Field(key), JobResult::Field(made)) => { self.atlas.insert(key, made); }
                (JobKey::Bitmap(key), JobResult::Bitmap(made)) if self.live_bitmaps.contains(&key) => {
                    self.atlas.insert_bitmap(key, made);
                }
                _ => continue,
            }
            arrived = true;
        }
        arrived
    }

    /// Drops caches for nodes absent from `seen`, syncs the atlas live set to the union of
    /// retained nodes' keys, and resets the per-rebuild inline generation budget.
    pub fn end_rebuild(&mut self, seen: &HashSet<u32>) {
        self.sync_epoch();
        self.nodes.retain(|id, _| seen.contains(id));
        self.publish_live();
        self.inline_spent = Duration::ZERO;
    }

    pub fn take_uploads(&mut self) -> Vec<Upload> {
        self.sync_epoch();
        self.atlas.take_uploads()
    }

    pub fn pending(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub fn reset(&mut self) {
        self.atlas.reset();
        self.epoch = self.atlas.epoch();
        self.generation = self.generation.wrapping_add(1);
        self.nodes.clear();
        self.live.clear();
        self.live_bitmaps.clear();
        self.in_flight.clear();
        self.inline_spent = Duration::ZERO;
        if let Some(workers) = &self.workers {
            workers.clear_and_drain();
        }
    }

    pub fn stats(&self) -> AtlasStats {
        self.atlas.stats()
    }

    #[cfg(test)]
    pub(crate) fn builds(&self) -> u64 {
        self.builds
    }

    #[cfg(test)]
    pub(crate) fn seed_live_node_cell(&mut self, id: u32, revision: u64, key: GlyphKey, width: u32, height: u32) {
        self.sync_epoch();
        let cell = Made::Cell(ref_text::field::Cell {
            width,
            height,
            rgba: vec![128; (width * height * 4) as usize],
            em: 40.,
            left: 0.,
            top: -0.8,
            plain: false,
        });
        let keys = HashSet::from([key]);
        self.mark_live(&keys);
        self.atlas.insert(key, cell);
        self.nodes.insert(
            id,
            CachedNode {
                revision, epoch: self.epoch, keys, bitmaps: HashMap::new(), scale: 1., runs: Vec::new(), complete: true,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::Receive;
    use ref_text::field::Cell;
    use std::sync::atomic::Ordering;

    /// Serializes tests that touch worker thread counters or process-wide `add_font` state.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn text_run(text: &str, x: f32, baseline: f32) -> TextRun {
        TextRun {
            text: text.into(),
            family: "Open Sans".into(),
            size: 20.,
            weight: 400,
            italic: false,
            color: 0x112233ff,
            spacing: 0.,
            x,
            baseline,
        }
    }

    fn vertex_count(runs: &[NodeRun]) -> usize {
        runs.iter().flat_map(|r| &r.spans).map(|span| span.vertices.len()).sum()
    }

    #[test]
    fn mixed_run_keeps_consecutive_spans_in_glyph_order() {
        crate::types::init_cbdt_fixture();
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        let runs = [TextRun {
            family: "MiRef CBDT Text".into(),
            ..text_run("AA❤\u{fe0f}A", 0., 20.)
        }];
        let run = &glyphs.node(1, 1, &runs, 1., false)[0];
        let spans: Vec<_> = run.spans.iter().map(|span| (span.kind, span.page, span.vertices.len())).collect();
        assert_eq!(spans, [
            (PageKind::Field, 0, 12), (PageKind::Bitmap, 0, 6), (PageKind::Field, 0, 6),
        ]);
    }

    fn synthetic_cell(w: u32, h: u32) -> Made {
        Made::Cell(Cell {
            width: w,
            height: h,
            rgba: vec![128; (w * h * 4) as usize],
            em: 40.,
            left: 0.,
            top: -0.8,
            plain: false,
        })
    }

    #[test]
    fn node_is_built_once_copied_afterwards_and_rebuilt_on_revision_or_reset() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        let runs = [text_run("Hi!", 10., 30.)];

        let first = glyphs.node(1, 1, &runs, 1., false).to_vec();
        assert_eq!(glyphs.builds, 1);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].origin, [10., 30.]);
        assert_eq!(first[0].color, 0x112233ff);
        assert_eq!(vertex_count(&first), 3 * 6);
        assert_eq!(glyphs.take_uploads().len(), 3);
        assert!(glyphs.take_uploads().is_empty());

        // Same revision and epoch: cache hit, no rebuild, identical quads.
        let second = glyphs.node(1, 1, &runs, 1., false).to_vec();
        assert_eq!(glyphs.builds, 1);
        assert_eq!(second, first);
        assert!(glyphs.take_uploads().is_empty());

        // New revision: rebuilds node, reuses glyphs already in the atlas.
        let updated = [text_run("Hi!", 25., 40.)];
        let third = glyphs.node(1, 2, &updated, 1., false).to_vec();
        assert_eq!(glyphs.builds, 2);
        assert_eq!(third[0].origin, [25., 40.]);
        assert!(glyphs.take_uploads().is_empty());

        // Reset empties the atlas and forces a rebuild with fresh uploads.
        glyphs.reset();
        let after_reset = glyphs.node(1, 2, &updated, 1., false).to_vec();
        assert_eq!(glyphs.builds, 3);
        assert_eq!(after_reset, third);
        assert_eq!(glyphs.take_uploads().len(), 3);
    }

    #[test]
    fn missing_glyph_does_not_hide_rest_of_run_and_late_cell_completes_node() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let wake = Arc::new(Mailbox::default());
        // Zero inline budget guarantees deterministic queuing of missing glyphs to worker threads.
        let mut glyphs = Glyphs::with_budget(Some(wake.clone()), Duration::ZERO);

        // Pre-populate only 'A' in the atlas so 'B' and 'C' are missing.
        let run_a = text_run("A", 0., 20.);
        let g_a = run_glyphs("A", &run_style(&run_a)).remove(0);
        let made_a = field::generate(&g_a.face, g_a.key.glyph);
        glyphs.atlas.insert(g_a.key, made_a);
        glyphs.take_uploads();

        let runs = [text_run("ABC", 4., 24.)];
        let partial = glyphs.node(7, 1, &runs, 1., false).to_vec();
        // 'A' is drawn immediately even though 'B' and 'C' are missing.
        assert_eq!(vertex_count(&partial), 6);
        assert!(glyphs.pending());
        // All keys of node 7 (including missing 'B' and 'C') are already in the live set.
        assert_eq!(glyphs.nodes[&7].keys.len(), 3);
        assert!(glyphs.nodes[&7].keys.iter().all(|k| glyphs.live.contains(k)));

        // Wait on the mailbox condition (no sleep) until workers deliver every missing cell.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut any_arrived = false;
        while glyphs.pending() {
            if glyphs.receive() {
                any_arrived = true;
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for glyph workers");
            let msg = wake.receive(Some(left));
            assert!(!matches!(msg, Receive::Closed));
        }
        assert!(any_arrived);
        assert!(!glyphs.pending());
        assert_eq!(glyphs.take_uploads().len(), 2);

        // Next node() rebuilds and completes with all 3 glyphs; the call after is a cache hit.
        let complete = glyphs.node(7, 1, &runs, 1., false).to_vec();
        assert_eq!(vertex_count(&complete), 3 * 6);
        let builds_after_complete = glyphs.builds;
        let cached = glyphs.node(7, 1, &runs, 1., false).to_vec();
        assert_eq!(glyphs.builds, builds_after_complete);
        assert_eq!(cached, complete);
    }

    #[test]
    fn non_live_eviction_keeps_live_and_hidden_nodes_cached_without_bumping_epoch() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        let run1 = [text_run("Hi", 0., 20.)];
        let run2 = [text_run("Ok", 0., 40.)];

        // Node 1 is visible and built; node 2 is hidden and only touched.
        let built1 = glyphs.node(1, 1, &run1, 1., false).to_vec();
        glyphs.touch(2, 1, &run2);
        glyphs.end_rebuild(&HashSet::from([1, 2]));
        assert_eq!(glyphs.builds, 1);
        assert!(glyphs.nodes[&2].runs.is_empty());
        assert!(!glyphs.nodes[&2].complete);

        let epoch = glyphs.atlas.epoch();
        // Fill all ATLAS_PAGES (8) with large non-live cells (one 600x600 cell per 1024x1024 page).
        for i in 0..ATLAS_PAGES as u32 {
            glyphs.atlas.insert(GlyphKey { face: u32::MAX, glyph: i }, synthetic_cell(600, 600));
        }
        assert_eq!(glyphs.stats().pages, ATLAS_PAGES);

        // Inserting another large cell must evict non-live cells without bumping the epoch.
        glyphs.atlas.insert(GlyphKey { face: u32::MAX, glyph: 100 }, synthetic_cell(600, 600));
        assert!(glyphs.stats().evicted > 0);
        assert_eq!(glyphs.atlas.epoch(), epoch);

        // Node 1 stays a cache hit even after touch() while hidden, and its glyphs remain Ready.
        glyphs.touch(1, 1, &run1);
        let reused = glyphs.node(1, 1, &run1, 1., false).to_vec();
        assert_eq!(glyphs.builds, 1);
        assert_eq!(reused, built1);
        for &k in &glyphs.nodes[&1].keys {
            assert!(matches!(glyphs.atlas.lookup(k), Lookup::Ready(_)));
        }
        // Hidden node 2's keys are still live, and making node 2 visible builds its quads.
        for &k in &glyphs.nodes[&2].keys {
            assert!(glyphs.live.contains(&k));
        }
        let built2 = glyphs.node(2, 1, &run2, 1., false).to_vec();
        assert_eq!(glyphs.builds, 2);
        assert_eq!(vertex_count(&built2), 2 * 6);

        // Dropping node 2 in end_rebuild removes its cache and drops its unique keys from live.
        let node2_keys = glyphs.nodes[&2].keys.clone();
        glyphs.end_rebuild(&HashSet::from([1]));
        assert!(!glyphs.nodes.contains_key(&2));
        for k in node2_keys {
            assert!(!glyphs.live.contains(&k));
        }
    }

    #[test]
    fn sync_mode_leaves_nothing_pending() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        let runs = [
            text_run("The quick brown fox", 0., 20.),
            text_run("0123456789 jumps!", 0., 44.),
        ];
        let built = glyphs.node(1, 1, &runs, 1., false).to_vec();
        assert!(!glyphs.pending());
        assert!(!glyphs.receive());
        assert_eq!(built.len(), 2);
        // 16 non-space chars in run 0 + 16 non-space chars in run 1.
        assert_eq!(vertex_count(&built), 32 * 6);
        assert!(!glyphs.take_uploads().is_empty());
        assert!(glyphs.take_uploads().is_empty());
    }

    #[test]
    fn drop_joins_every_worker_thread_and_reset_drops_stale_work() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let wake = Arc::new(Mailbox::default());
        let mut glyphs = Glyphs::with_budget(Some(wake.clone()), Duration::ZERO);

        // Queue many missing glyphs so workers are actively busy, then reset immediately.
        let runs = [text_run("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 0., 20.)];
        glyphs.node(1, 1, &runs, 1., false);
        assert!(glyphs.pending());
        glyphs.reset();
        assert!(!glyphs.pending());
        // Any in-flight pre-reset result must be discarded by receive() and not populate the atlas.
        assert!(!glyphs.receive());
        assert_eq!(glyphs.stats().glyphs, 0);

        // Drop must stop and join all GLYPH_THREADS workers before returning.
        drop(glyphs);
        assert_eq!(LIVE_WORKERS.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn font_change_bumps_epoch_and_rebuilds_cached_nodes() {
        let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        let runs = [text_run("Hi", 0., 20.)];
        glyphs.node(1, 1, &runs, 1., false);
        assert_eq!(glyphs.builds, 1);
        let epoch_before = glyphs.epoch();

        ref_text::add_font(include_bytes!("../../ref-text/fonts/OpenSans-Light.ttf").to_vec());
        assert_ne!(glyphs.epoch(), epoch_before);
        // receive() must report the epoch change even with no worker jobs, then settle.
        assert!(glyphs.receive());
        assert!(!glyphs.receive());
        let rebuilt = glyphs.node(1, 1, &runs, 1., false).to_vec();
        assert_eq!(glyphs.builds, 2);
        assert_eq!(vertex_count(&rebuilt), 2 * 6);
        assert_eq!(glyphs.take_uploads().len(), 2);
    }

    #[test]
    fn begin_rebuild_prunes_deleted_and_stale_nodes_before_new_inserts() {
        let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut glyphs = Glyphs::new(None);
        // Fill all ATLAS_PAGES (8) with live Board 1 nodes (nodes 1..=8).
        for i in 0..ATLAS_PAGES as u32 {
            glyphs.seed_live_node_cell(i + 1, 1, GlyphKey { face: u32::MAX, glyph: i }, 600, 600);
        }
        assert_eq!(glyphs.stats().pages, ATLAS_PAGES);

        // Board switch / deletion: only node 1 survives (unchanged), node 2 changed revision,
        // nodes 3..=8 were deleted. Pruning before inserts must free pages 2..=8 for reuse.
        assert!(!glyphs.begin_rebuild(|id, rev| id == 1 && rev == 1));
        assert!(glyphs.nodes.contains_key(&1));
        assert!(!glyphs.nodes.contains_key(&2));
        assert_eq!(glyphs.nodes.len(), 1);

        // A new hidden node touched before visible inserts stays live too.
        let hidden_run = [text_run("Z", 0., 20.)];
        glyphs.touch(99, 1, &hidden_run);
        let hidden_keys = glyphs.nodes[&99].keys.clone();

        // Inserting new large cells must evict deleted/stale nodes' cells instead of adding page 9.
        let new_key = GlyphKey { face: u32::MAX, glyph: 100 };
        glyphs.mark_live(&HashSet::from([new_key]));
        glyphs.atlas.insert(new_key, synthetic_cell(600, 600));
        assert_eq!(glyphs.stats().pages, ATLAS_PAGES);
        assert!(glyphs.stats().evicted > 0);
        assert!(matches!(glyphs.atlas.lookup(GlyphKey { face: u32::MAX, glyph: 0 }), Lookup::Ready(_)));
        assert!(hidden_keys.iter().all(|k| glyphs.live.contains(k)));
    }
}

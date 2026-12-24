//! Metal objects live on the render thread; AppKit views stay on the main thread.
pub(crate) mod raster;
pub(crate) mod video;

pub use crate::media::{cpu_allocation_pct, set_cpu_allocation_pct, set_memory_release};
pub use crate::types::{
    Board, Bounds, Media, MediaProgress, PerfMode, RenderedImage, Stats, TextMode,
    encode_rgba_png, extract_file_frame_png, sample_pixel, use_display_values,
    use_performance_mode, use_rust_text, use_screen_color_profile, use_text_mode,
};

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use objc2::rc::Retained;
use objc2_quartz_core::CAMetalLayer;
use crate::{gpu, mailbox::{Mailbox, Receive}, media, protocol, scene::Scene};

type ExportReply = Box<dyn FnOnce(Result<RenderedImage, String>) + Send>;
type FrameReply = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;
struct Export { frame: Vec<u8>, board: Board, reply: ExportReply }
struct FrameExtract { binding_gen: Option<u64>, item_id: String, reply: FrameReply }
struct Shared {
    binding_gen: u64,
    bounds: Bounds,
    board: Board,
    rebound: bool,
    suspended: bool,
    detach: Option<gpu::Detach>,
    purge: bool,
    budget: Option<u64>,
    text_mode: Option<TextMode>,
    perf_mode: Option<PerfMode>,
    screen_color_profile: Option<bool>,
    media: Vec<(u64, Media)>,
    exports: Vec<Export>,
    frame_extracts: Vec<FrameExtract>,
}

pub struct Renderer {
    renderer_id: u64,
    mailbox: Arc<Mailbox>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
    /// The system's id of the display the window is on; 0 until known.
    display: Arc<AtomicU32>,
}
// CALayer is thread safe for rendering and retained until the surface is dropped.
// This wrapper never touches AppKit. All view hierarchy changes stay in the host.
struct MetalLayer(Retained<CAMetalLayer>);
unsafe impl Send for MetalLayer {}

impl Renderer {
    pub fn start(layer: Retained<CAMetalLayer>, report: impl Fn(Stats) + Send + 'static) -> Result<Self, String> {
        Self::start_with_callbacks(layer, report, |_| {})
    }
    pub fn start_with_callbacks(layer: Retained<CAMetalLayer>, report: impl Fn(Stats) + Send + 'static,
        media_report: impl Fn(MediaProgress) + Send + 'static) -> Result<Self, String> {
        let renderer_id = media::next_renderer_id();
        let mailbox = Arc::new(Mailbox::default());
        let shared = Arc::new(Mutex::new(Shared {
            binding_gen: 0,
            bounds: Bounds::default(),
            board: Board::default(),
            rebound: false,
            suspended: false,
            detach: None,
            purge: false,
            budget: None,
            text_mode: None,
            perf_mode: None,
            screen_color_profile: None,
            media: Vec::new(),
            exports: Vec::new(),
            frame_extracts: Vec::new(),
        }));
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let worker_mailbox = mailbox.clone();
        let worker_shared = shared.clone();
        let display = Arc::new(AtomicU32::new(0));
        let worker_display = display.clone();
        let layer = MetalLayer(layer);
        let thread = std::thread::Builder::new().name("ref-canvas-render".into()).spawn(move || {
            objc2::rc::autoreleasepool(|_| {
                let mut gpu = match gpu::Gpu::new_for_renderer(Some(&layer.0), renderer_id, Some(worker_mailbox.clone())) {
                    Ok(gpu) => { let _ = ready_tx.send(Ok(())); gpu }
                    Err(error) => { let _ = ready_tx.send(Err(error)); return; }
                };
                let mut scene = Scene::default();
                let mut active_gen = 0u64;
                let mut is_suspended = false;
                let mut last_draw = Instant::now();
                let mut last_report = Instant::now();
                let mut released = false;
                let mut active = false;
                let mut retry = false;
                loop {
                    gpu.follow_display(active && !is_suspended, worker_display.load(Ordering::Relaxed));
                    let timeout = if is_suspended { None }
                        else if active { Some(gpu.nap()) }
                        else if !released { Some(Duration::from_secs(1).saturating_sub(last_draw.elapsed())) } else { None };
                    let incoming = worker_mailbox.receive(timeout);
                    if matches!(incoming, Receive::Closed) { break; }
                    let work = crate::timing::frame::enabled().then(Instant::now);
                    let (binding_gen, bounds, board, rebound, suspended, detach, purge, budget, text_mode, perf_mode, screen_color_profile, media_cmds, exports, frame_extracts) = {
                        let mut shared = worker_shared.lock().unwrap();
                        (
                            shared.binding_gen,
                            shared.bounds,
                            shared.board.clone(),
                            std::mem::take(&mut shared.rebound),
                            shared.suspended,
                            shared.detach.take(),
                            std::mem::take(&mut shared.purge),
                            shared.budget.take(),
                            shared.text_mode.take(),
                            shared.perf_mode.take(),
                            shared.screen_color_profile.take(),
                            std::mem::take(&mut shared.media),
                            std::mem::take(&mut shared.exports),
                            std::mem::take(&mut shared.frame_extracts),
                        )
                    };
                    let mut changed = text_mode.is_some() || budget.is_some();
                    changed |= gpu.sync_global_perf();
                    if let Some(mode) = perf_mode { changed |= gpu.set_performance_mode(mode); }
                    if let Some(on) = screen_color_profile { changed |= gpu.set_screen_color_profile(on); }
                    if let Some(mode) = text_mode { gpu.set_text_mode(mode); }
                    for export in exports {
                        let result = (|| {
                            let mut scene = Scene::default();
                            let frame = protocol::decode(&export.frame).map_err(|e| e.to_string())?;
                            scene.apply(frame).map_err(|e| e.to_string())?;
                            // Independent caches and bounds keep exports separate from the live canvas.
                            let mut offscreen = gpu::Gpu::new(None)?;
                            offscreen.set_text_mode(gpu.text_mode());
                            offscreen.export(&scene, &export.board)
                        })();
                        (export.reply)(result);
                    }
                    if let Some(bytes) = budget { gpu.set_texture_budget(bytes); }
                    // Apply detach even when a rebind was queued before this wakeup.
                    match detach {
                        Some(gpu::Detach::Park) => gpu.park(binding_gen),
                        Some(gpu::Detach::Release) => gpu.suspend(binding_gen),
                        None => {}
                    }
                    if suspended {
                        for req in frame_extracts {
                            (req.reply)(Err("Renderer is suspended".into()));
                        }
                        if detach.is_some() {
                            scene = Scene::default();
                            active_gen = binding_gen;
                            is_suspended = true;
                            released = true;
                            retry = false;
                            active = false;
                        }
                        if purge { gpu.purge_images(); media::release_memory(); }
                        if detach.is_some() || changed || purge {
                            report(gpu.stats());
                            last_report = Instant::now();
                        }
                        continue;
                    }
                    if rebound || is_suspended || active_gen != binding_gen {
                        scene = Scene::default();
                        gpu.rebind(&board);
                        active_gen = binding_gen;
                        is_suspended = false;
                        retry = false;
                        changed = true;
                    }
                    if let Receive::Packets(packets) = incoming {
                        let valid: Vec<_> = packets.into_iter().filter(|p| p.binding_gen == active_gen).collect();
                        if !valid.is_empty() {
                            crate::timing::frame::record("c.packets", valid.len() as f64);
                            for packet in valid {
                                match protocol::decode(&packet.bytes).and_then(|frame| scene.apply(frame)) {
                                    Ok(()) => changed = true,
                                    Err(error) => eprintln!("Native canvas rejected a frame: {error}"),
                                }
                            }
                        }
                    }
                    let media_cmds: Vec<Media> = media_cmds
                        .into_iter()
                        .filter(|(g, _)| *g == active_gen)
                        .map(|(_, m)| m)
                        .collect();
                    gpu.set_media(media_cmds);
                    if purge { gpu.purge_images(); media::release_memory(); changed = true; }
                    changed |= gpu.set_bounds(bounds);
                    let (media_changed, progress) = gpu.update_media(&scene, &board, worker_mailbox.clone());
                    changed |= media_changed;
                    for req in frame_extracts {
                        if req.binding_gen.is_some_and(|g| g != active_gen) {
                            (req.reply)(Err("Renderer rebound before frame extraction".into()));
                        } else {
                            let result = gpu.extract_media_frame(&scene, &board, &req.item_id);
                            (req.reply)(result);
                        }
                    }
                    if !progress.is_empty() && worker_mailbox.binding_gen() == active_gen && !worker_mailbox.is_suspended() {
                        for progress in progress {
                            if progress.binding_gen == active_gen {
                                media_report(progress);
                            }
                        }
                    }
                    // Waiting for media or a decode needs a tick, not a new frame on screen.
                    if changed || retry || gpu.animating() {
                        let start = Instant::now();
                        let _span = crate::timing::frame::span("c.draw");
                        retry = gpu.draw(&scene);
                        // Work per drawn frame: decode/apply, media, rebuild, encode, submit; not the vsync wait.
                        if let Some(work) = work {
                            crate::timing::frame::record("c.work", work.elapsed().saturating_sub(gpu.acquire_wait).as_secs_f64() * 1000.);
                        }
                        last_draw = Instant::now(); released = false;
                        if last_report.elapsed() >= Duration::from_secs(1) {
                            let mut stats = gpu.stats(); stats.frame_ms = start.elapsed().as_secs_f64()*1000.; stats.nodes = scene.nodes.len();
                            report(stats); last_report = Instant::now();
                        }
                    } else if !released && last_draw.elapsed() >= Duration::from_secs(1) {
                        gpu.release_idle(); released = true;
                    }
                    active = retry || gpu.busy() || gpu.animating();
                }
                // Surface must die before the retained CAMetalLayer.
                drop(gpu); drop(layer);
                worker_mailbox.close();
            });
        }).map_err(|e| e.to_string())?;
        match ready_rx.recv().map_err(|e| e.to_string())? {
            Ok(()) => Ok(Self { renderer_id, mailbox, shared, thread: Some(thread), display }),
            Err(error) => { let _ = thread.join(); Err(error) }
        }
    }
    pub fn binding_gen(&self) -> u64 { self.shared.lock().unwrap().binding_gen }
    /// Atomically binds the renderer to a new board/session generation, dropping queued stale
    /// frames, media commands and decode completions while keeping `render_image` exports intact.
    pub fn rebind(&self, board: Board, bounds: Bounds) -> u64 {
        // No frame to validate, so the rebind always commits.
        self.bind(board, bounds, None).unwrap_or_else(|_| self.binding_gen())
    }
    /// Rebinds and queues `frame` as the first frame of the new generation in one wakeup, so the
    /// render thread never presents an empty scene (a transparent hole on macOS) between tabs.
    pub fn rebind_with_frame(&self, board: Board, bounds: Bounds, frame: Option<Vec<u8>>) -> Result<u64, String> {
        self.bind(board, bounds, frame)
    }
    fn bind(&self, mut board: Board, bounds: Bounds, frame: Option<Vec<u8>>) -> Result<u64, String> {
        let mut shared = self.shared.lock().unwrap();
        let next = board.binding_gen.max(shared.binding_gen.saturating_add(1));
        // The mailbox is advanced with the frame already queued: a rejected frame leaves the old
        // binding untouched, so the window keeps showing the board it is actually bound to.
        let next = match frame {
            Some(bytes) => self.mailbox.rebind_with(next, bytes).map_err(|error| error.to_string())?,
            None => self.mailbox.rebind(next),
        };
        board.binding_gen = next;
        shared.binding_gen = next;
        shared.board = board;
        shared.bounds = bounds;
        shared.rebound = true;
        shared.suspended = false;
        shared.media.clear();
        media::rebind_renderer(self.renderer_id, next);
        Ok(next)
    }
    /// Suspends live rendering for a hidden/minimized window, advancing `binding_gen`, draining
    /// queued frames/media/decodes and purging GPU textures until the next `rebind`.
    pub fn suspend(&self) -> u64 {
        self.detach(gpu::Detach::Release)
    }

    /// Detaches the current tab and keeps its decoded images in this renderer's cache.
    pub fn park(&self) -> u64 {
        self.detach(gpu::Detach::Park)
    }

    fn detach(&self, detach: gpu::Detach) -> u64 {
        let mut shared = self.shared.lock().unwrap();
        let next = shared.binding_gen.saturating_add(1);
        shared.binding_gen = next;
        shared.board.binding_gen = next;
        shared.suspended = true;
        // A later park or rebind cannot undo a pending full suspend.
        if shared.detach != Some(gpu::Detach::Release) {
            shared.detach = Some(detach);
        }
        shared.media.clear();
        self.mailbox.suspend(next);
        media::rebind_renderer(self.renderer_id, next);
        next
    }
    pub fn frame(&self, bytes: Vec<u8>) -> Result<(), String> { self.mailbox.send(bytes).map_err(|e| e.to_string()) }
    pub fn frame_for(&self, binding_gen: u64, bytes: Vec<u8>) -> Result<bool, String> {
        self.mailbox.send_for(binding_gen, bytes).map_err(|e| e.to_string())
    }
    /// Queues a complete export frame; the callback runs on the render thread.
    pub fn render_image(&self, frame: Vec<u8>, reply: impl FnOnce(Result<RenderedImage, String>) + Send + 'static) {
        let mut shared = self.shared.lock().unwrap();
        let board = shared.board.clone();
        shared.exports.push(Export { frame, board, reply: Box::new(reply) });
        drop(shared);
        self.mailbox.wake();
    }
    /// Queues a complete export frame for an explicit board, independent of the live binding.
    pub fn render_image_for(&self, board: Board, frame: Vec<u8>, reply: impl FnOnce(Result<RenderedImage, String>) + Send + 'static) {
        self.shared.lock().unwrap().exports.push(Export { frame, board, reply: Box::new(reply) });
        self.mailbox.wake();
    }
    /// The display the window is on now: animations keep its beat.
    pub fn display(&self, id: u32) { self.display.store(id, Ordering::Relaxed); }
    pub fn bounds(&self, bounds: Bounds) { self.shared.lock().unwrap().bounds = bounds; self.mailbox.wake(); }
    pub fn board(&self, mut board: Board) {
        let mut shared = self.shared.lock().unwrap();
        if board.needs_rebind(&shared.board, shared.suspended) {
            // A host that passes the default `binding_gen: 0` still gets a fresh generation when the
            // root or board changed, so stale decodes and media from the old board are dropped and an
            // in-flight decode from the old root cannot blacklist an image on the new one.
            let next = board.binding_gen.max(shared.binding_gen.saturating_add(1));
            let next = self.mailbox.rebind(next);
            board.binding_gen = next;
            shared.binding_gen = next;
            shared.board = board;
            shared.rebound = true;
            shared.suspended = false;
            shared.media.clear();
            media::rebind_renderer(self.renderer_id, next);
        } else {
            board.binding_gen = shared.binding_gen;
            shared.board = board;
            self.mailbox.wake();
        }
    }
    pub fn media(&self, media: Media) {
        let mut shared = self.shared.lock().unwrap();
        if !shared.suspended {
            let binding_gen = shared.binding_gen;
            shared.media.push((binding_gen, media));
            self.mailbox.wake();
        }
    }
    pub fn media_for(&self, binding_gen: u64, media: Media) -> bool {
        let mut shared = self.shared.lock().unwrap();
        if !shared.suspended && shared.binding_gen == binding_gen {
            shared.media.push((binding_gen, media));
            self.mailbox.wake();
            true
        } else {
            false
        }
    }
    /// Releases image textures and decoded memory; visible images reload on demand.
    pub fn release_images(&self) { self.shared.lock().unwrap().purge = true; self.mailbox.wake(); }
    /// Updates the GPU texture cache budget in bytes; excess off-screen textures are evicted immediately.
    pub fn set_texture_budget(&self, bytes: u64) { self.shared.lock().unwrap().budget = Some(bytes); self.mailbox.wake(); }
    /// Switches canvas text rendering mode (ignored when `MIREF_TEXT` is set).
    pub fn set_text_mode(&self, mode: TextMode) { self.shared.lock().unwrap().text_mode = Some(mode); self.mailbox.wake(); }
    /// Updates the performance / mip-cache mode (`memory`, `disk`, `noCache`, `lowZoom`).
    pub fn set_performance_mode(&self, mode: PerfMode) {
        self.shared.lock().unwrap().perf_mode = Some(mode);
        self.mailbox.wake();
    }
    /// Toggles `useScreenColorProfile` (sRGB vs active display `CGColorSpace` on `CAMetalLayer`).
    pub fn set_screen_color_profile(&self, on: bool) {
        self.shared.lock().unwrap().screen_color_profile = Some(on);
        self.mailbox.wake();
    }
    /// Applies `performanceMode`, `cpuAllocationPct`, and `useScreenColorProfile` on this renderer and shared pool.
    pub fn configure_perf(&self, mode: &str, cpu_pct: u8, screen_profile: bool) {
        crate::configure_perf(mode, cpu_pct, screen_profile);
        let mut shared = self.shared.lock().unwrap();
        shared.perf_mode = Some(PerfMode::parse(mode));
        shared.screen_color_profile = Some(screen_profile);
        drop(shared);
        self.mailbox.wake();
    }
    /// Extracts the current displayed frame of a GIF, animated WebP, or video node as PNG bytes.
    pub fn extract_media_frame(&self, item_id: String, reply: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static) {
        self.shared.lock().unwrap().frame_extracts.push(FrameExtract {
            binding_gen: None,
            item_id,
            reply: Box::new(reply),
        });
        self.mailbox.wake();
    }
    /// Extracts the current frame only if `binding_gen` is still live and mounted.
    pub fn extract_media_frame_for(
        &self,
        binding_gen: u64,
        item_id: String,
        reply: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
    ) -> bool {
        let mut shared = self.shared.lock().unwrap();
        if !shared.suspended && shared.binding_gen == binding_gen {
            shared.frame_extracts.push(FrameExtract {
                binding_gen: Some(binding_gen),
                item_id,
                reply: Box::new(reply),
            });
            drop(shared);
            self.mailbox.wake();
            true
        } else {
            false
        }
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        self.mailbox.close();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
        let leftover = std::mem::take(&mut self.shared.lock().unwrap().frame_extracts);
        for req in leftover {
            (req.reply)(Err("Renderer closed before frame extraction".into()));
        }
    }
}

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;
use crate::mailbox::Mailbox;
use crate::types::Pixels;

/// Full-size pixels being decoded at once across the whole process. Decoders must expand a PNG before shrinking it.
pub(crate) const DECODE_BUDGET: u64 = 192 * 1024 * 1024;
/// Maximum finished decodes buffered per renderer before workers skip that renderer to serve others.
const MAX_READY_PER_CLIENT: usize = 2;

static RELEASE: OnceLock<fn()> = OnceLock::new();
/// The host's allocator hook. Decoder threads call it so that freed pixels leave the process.
pub fn set_memory_release(release: fn()) { let _ = RELEASE.set(release); }
pub(crate) fn release_memory() { if let Some(release) = RELEASE.get() { release(); } }

static CPU_ALLOCATION_PCT: AtomicU8 = AtomicU8::new(100);

/// Converts `cpuAllocationPct` (`10..=100`) into an active worker concurrency cap in `1..=max_workers`.
pub fn worker_limit_for_pct(max_workers: usize, cpu_pct: u8) -> usize {
    let max_workers = max_workers.max(1);
    let pct = usize::from(cpu_pct.clamp(10, 100));
    ((max_workers * pct) / 100).clamp(1, max_workers)
}

/// Updates the `AtomicUsize` active-worker concurrency gate on the global decode [`SharedPool`].
pub fn set_cpu_allocation_pct(pct: u8) {
    let clamped = pct.clamp(10, 100);
    CPU_ALLOCATION_PCT.store(clamped, Ordering::Relaxed);
    if let Some(shared) = SHARED_POOL.get() {
        shared.set_cpu_allocation_pct(clamped);
    }
}

/// Returns the current `cpuAllocationPct` setting (`10..=100`).
pub fn cpu_allocation_pct() -> u8 {
    CPU_ALLOCATION_PCT.load(Ordering::Relaxed)
}

/// Wakes every registered live renderer's mailbox (used when global perf/colourspace settings change).
pub(crate) fn wake_all_renderers() {
    if let Some(shared) = SHARED_POOL.get() {
        shared.wake_all();
    }
}

static NEXT_RENDERER_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) fn next_renderer_id() -> u64 {
    NEXT_RENDERER_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub(crate) struct Request {
    pub renderer_id: u64,
    pub binding_gen: u64,
    pub key: String,
    pub path: PathBuf,
    pub side: u32,
    pub frame: usize,
    pub video: bool,
    pub cost: u64,
    /// Optional `boards/<id>/mips/<hash>_<side>.mip` cache path when `PerfMode::Disk` is active.
    pub disk_mip: Option<PathBuf>,
}

pub(crate) struct Decoded {
    pub renderer_id: u64,
    pub binding_gen: u64,
    pub key: String,
    pub result: Result<(Pixels, usize, f64), String>,
}

struct ClientState {
    mailbox: Arc<Mailbox>,
    binding_gen: u64,
    queue: VecDeque<Request>,
    /// Keys currently queued, decoding in-flight, or waiting in `ready` for `binding_gen`.
    active: HashSet<String>,
    /// Keys wanted by the latest `schedule` for `binding_gen`.
    wanted: HashSet<String>,
    /// Decoded results ready for the renderer to upload for `binding_gen`.
    ready: VecDeque<Decoded>,
}

impl ClientState {
    fn new(mailbox: Arc<Mailbox>, binding_gen: u64) -> Self {
        Self {
            mailbox,
            binding_gen,
            queue: VecDeque::new(),
            active: HashSet::new(),
            wanted: HashSet::new(),
            ready: VecDeque::new(),
        }
    }

    fn reset_for(&mut self, binding_gen: u64) -> VecDeque<Decoded> {
        self.binding_gen = binding_gen;
        self.queue.clear();
        self.active.clear();
        self.wanted.clear();
        std::mem::take(&mut self.ready)
    }
}

struct Work {
    clients: HashMap<u64, ClientState>,
    order: VecDeque<u64>,
    stopped: bool,
    decoding: u64,
    decode_budget: u64,
}

impl Work {
    fn new(decode_budget: u64) -> Self {
        Self {
            clients: HashMap::new(),
            order: VecDeque::new(),
            stopped: false,
            decoding: 0,
            decode_budget,
        }
    }

    fn has_queued(&self) -> bool {
        self.clients.values().any(|c| !c.queue.is_empty())
    }

    /// Round-robin across registered renderers so a busy or stalled window never starves another.
    fn pop_next(&mut self) -> Option<Request> {
        let len = self.order.len();
        for _ in 0..len {
            let id = self.order.pop_front()?;
            let Some(client) = self.clients.get_mut(&id) else {
                continue;
            };
            self.order.push_back(id);
            if client.ready.len() >= MAX_READY_PER_CLIENT {
                continue;
            }
            let Some(front) = client.queue.front() else {
                continue;
            };
            if self.decoding == 0 || self.decoding + front.cost <= self.decode_budget {
                let request = client.queue.pop_front().unwrap();
                self.decoding += request.cost;
                return Some(request);
            }
        }
        None
    }
}

type DecoderFn = Arc<dyn Fn(&Request) -> Result<(Pixels, usize, f64), String> + Send + Sync>;

fn decode_request(request: &Request) -> Result<(Pixels, usize, f64), String> {
    if let Some(mip_path) = &request.disk_mip
        && !request.video
        && request.frame == 0
        && let Some(hit) = crate::assets::read_disk_mip(mip_path, crate::types::display_values())
    {
        return Ok(hit);
    }
    let result = {
        #[cfg(target_os = "macos")]
        {
            objc2::rc::autoreleasepool(|_| if request.video {
                crate::macos::video::poster(&request.path, request.side).map(|pixels| (pixels, 1, 0.1))
            } else {
                crate::macos::raster::decode_image(&request.path, request.side, request.frame)
            })
        }
        #[cfg(target_os = "windows")]
        {
            if request.video {
                crate::windows::video::poster(&request.path, request.side).map(|pixels| (pixels, 1, 0.1))
            } else {
                crate::windows::raster::decode_image(&request.path, request.side, request.frame)
            }
        }
        #[cfg(target_os = "linux")]
        {
            if request.video {
                crate::linux::video::poster(&request.path, request.side).map(|pixels| (pixels, 1, 0.1))
            } else {
                crate::linux::raster::decode_image(&request.path, request.side, request.frame)
            }
        }
    };
    if let (Some(mip_path), Ok((pixels, count, delay))) = (&request.disk_mip, &result)
        && !request.video
        && request.frame == 0
        && *count == 1
    {
        let _ = crate::assets::write_disk_mip(
            mip_path,
            pixels,
            *count,
            *delay,
            crate::types::display_values(),
        );
    }
    result
}

pub(crate) struct SharedPool {
    work: Arc<(Mutex<Work>, Condvar)>,
    max_active: Arc<AtomicUsize>,
    #[cfg(test)]
    active_workers: Arc<AtomicUsize>,
    threads: Vec<JoinHandle<()>>,
}

static SHARED_POOL: OnceLock<Arc<SharedPool>> = OnceLock::new();

impl SharedPool {
    pub(crate) fn global() -> Arc<SharedPool> {
        SHARED_POOL.get_or_init(|| {
            let count = std::thread::available_parallelism()
                .map_or(4, usize::from)
                .saturating_sub(2)
                .clamp(2, 6);
            let limit = worker_limit_for_pct(count, cpu_allocation_pct());
            Self::spawn(count, limit, DECODE_BUDGET, Arc::new(decode_request))
        }).clone()
    }

    #[cfg(test)]
    pub(crate) fn with_decoder(thread_count: usize, decode_budget: u64, decoder: DecoderFn) -> Arc<SharedPool> {
        let count = thread_count.max(1);
        Self::spawn(count, count, decode_budget, decoder)
    }

    fn spawn(thread_count: usize, initial_limit: usize, decode_budget: u64, decoder: DecoderFn) -> Arc<SharedPool> {
        let work = Arc::new((Mutex::new(Work::new(decode_budget)), Condvar::new()));
        let max_active = Arc::new(AtomicUsize::new(initial_limit.clamp(1, thread_count.max(1))));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::with_capacity(thread_count);
        for index in 0..thread_count {
            let shared = work.clone();
            let max_active = max_active.clone();
            let active_workers = active_workers.clone();
            let decoder = decoder.clone();
            threads.push(
                std::thread::Builder::new()
                    .name(format!("ref-canvas-decode-{index}"))
                    .spawn(move || {
                        #[cfg(target_os = "windows")]
                        let _com = crate::windows::video::ComGuard::new();
                        loop {
                            let request = {
                                let (lock, ready) = &*shared;
                                let mut work = lock.lock().unwrap();
                                let mut rested = false;
                                loop {
                                    if work.stopped { break None; }
                                    let limit = max_active.load(Ordering::Acquire).max(1);
                                    if active_workers.load(Ordering::Acquire) < limit
                                        && let Some(req) = work.pop_next()
                                    {
                                        active_workers.fetch_add(1, Ordering::AcqRel);
                                        break Some(req);
                                    }
                                    if rested {
                                        work = ready.wait(work).unwrap();
                                        continue;
                                    }
                                    let (next, wait) = ready.wait_timeout(work, Duration::from_millis(400)).unwrap();
                                    work = next;
                                    if wait.timed_out() && !work.has_queued() {
                                        rested = true;
                                        drop(work);
                                        release_memory();
                                        work = lock.lock().unwrap();
                                    }
                                }
                            };
                            let Some(request) = request else { break; };
                            // A decoder that panics must not leak its budget or active worker slot,
                            // or every window stops decoding once `decoding` reaches 192 MiB.
                            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decoder(&request)))
                                .unwrap_or_else(|_| Err("Image decoder panicked".into()));
                            let mut discarded = None;
                            let wake_mailbox = {
                                let mut work = shared.0.lock().unwrap();
                                active_workers.fetch_sub(1, Ordering::AcqRel);
                                work.decoding = work.decoding.saturating_sub(request.cost);
                                if let Some(client) = work.clients.get_mut(&request.renderer_id) {
                                    if client.binding_gen == request.binding_gen {
                                        if client.wanted.contains(&request.key) {
                                            client.ready.push_back(Decoded {
                                                renderer_id: request.renderer_id,
                                                binding_gen: request.binding_gen,
                                                key: request.key.clone(),
                                                result,
                                            });
                                            Some(client.mailbox.clone())
                                        } else {
                                            client.active.remove(&request.key);
                                            discarded = Some(result);
                                            None
                                        }
                                    } else {
                                        // Stale binding_gen: client.active already belongs to a newer generation.
                                        discarded = Some(result);
                                        None
                                    }
                                } else {
                                    discarded = Some(result);
                                    None
                                }
                            };
                            shared.1.notify_all();
                            // Drop discarded pixel buffers and wake mailbox outside the pool lock.
                            drop(discarded);
                            if let Some(mailbox) = wake_mailbox {
                                mailbox.wake();
                            }
                            release_memory();
                        }
                    })
                    .expect("create image decoder"),
            );
        }
        Arc::new(Self {
            work,
            max_active,
            #[cfg(test)]
            active_workers,
            threads,
        })
    }

    pub(crate) fn set_cpu_allocation_pct(&self, pct: u8) {
        let limit = worker_limit_for_pct(self.threads.len(), pct);
        self.set_max_active_workers(limit);
    }

    pub(crate) fn set_max_active_workers(&self, max: usize) {
        let clamped = max.clamp(1, self.threads.len().max(1));
        self.max_active.store(clamped, Ordering::Release);
        let _guard = self.work.0.lock().unwrap();
        drop(_guard);
        self.work.1.notify_all();
    }

    pub(crate) fn wake_all(&self) {
        let mailboxes: Vec<Arc<Mailbox>> = {
            let work = self.work.0.lock().unwrap();
            work.clients.values().map(|c| c.mailbox.clone()).collect()
        };
        for mailbox in mailboxes {
            mailbox.wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn max_active_workers(&self) -> usize {
        self.max_active.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn active_workers(&self) -> usize {
        self.active_workers.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn thread_count(&self) -> usize {
        self.threads.len()
    }

    /// Test hook: the generation a renderer is registered at, or `None` when it has no client.
    #[cfg(test)]
    pub(crate) fn binding_gen_of(&self, renderer_id: u64) -> Option<u64> {
        self.work.0.lock().unwrap().clients.get(&renderer_id).map(|client| client.binding_gen)
    }

    fn register(&self, renderer_id: u64, mailbox: Arc<Mailbox>, binding_gen: u64) {
        let mut work = self.work.0.lock().unwrap();
        if let Some(client) = work.clients.get_mut(&renderer_id) {
            client.mailbox = mailbox;
            if binding_gen > client.binding_gen {
                let dropped = client.reset_for(binding_gen);
                drop(work);
                drop(dropped);
                self.work.1.notify_all();
            }
            return;
        }
        work.clients.insert(renderer_id, ClientState::new(mailbox, binding_gen));
        work.order.push_back(renderer_id);
    }

    pub(crate) fn rebind(&self, renderer_id: u64, binding_gen: u64) {
        let dropped = {
            let mut work = self.work.0.lock().unwrap();
            let Some(client) = work.clients.get_mut(&renderer_id) else { return; };
            if binding_gen < client.binding_gen { return; }
            if binding_gen > client.binding_gen {
                client.reset_for(binding_gen)
            } else {
                // Same generation (a purge, not a board switch): cancel what has not started, but
                // keep in-flight keys in `active` so their completion is not decoded a second time.
                let mut dropped = VecDeque::new();
                client.wanted.clear();
                for request in std::mem::take(&mut client.queue) {
                    client.active.remove(&request.key);
                }
                for decoded in std::mem::take(&mut client.ready) {
                    client.active.remove(&decoded.key);
                    dropped.push_back(decoded);
                }
                dropped
            }
        };
        drop(dropped);
        self.work.1.notify_all();
    }

    fn schedule(&self, renderer_id: u64, binding_gen: u64, requests: Vec<Request>) {
        let dropped = {
            let mut work = self.work.0.lock().unwrap();
            let Some(client) = work.clients.get_mut(&renderer_id) else { return; };
            if binding_gen < client.binding_gen {
                return;
            }
            let mut dropped = VecDeque::new();
            if binding_gen > client.binding_gen {
                dropped = client.reset_for(binding_gen);
            }
            client.wanted = requests
                .iter()
                .filter(|r| r.renderer_id == renderer_id && r.binding_gen == binding_gen)
                .map(|r| r.key.clone())
                .collect();
            let old_queue = std::mem::take(&mut client.queue);
            for req in old_queue {
                client.active.remove(&req.key);
            }
            // Drop buffered results that are no longer wanted for this frame so RAM and ready slots free immediately.
            let old_ready = std::mem::take(&mut client.ready);
            for dec in old_ready {
                if dec.binding_gen == binding_gen && client.wanted.contains(&dec.key) {
                    client.ready.push_back(dec);
                } else {
                    if dec.binding_gen == binding_gen {
                        client.active.remove(&dec.key);
                    }
                    dropped.push_back(dec);
                }
            }
            for req in requests {
                if req.renderer_id != renderer_id || req.binding_gen != binding_gen {
                    continue;
                }
                if client.active.insert(req.key.clone()) {
                    client.queue.push_back(req);
                }
            }
            dropped
        };
        drop(dropped);
        self.work.1.notify_all();
    }

    fn receive(&self, renderer_id: u64, expected_binding_gen: u64) -> Option<Decoded> {
        let (result, discarded) = {
            let mut work = self.work.0.lock().unwrap();
            let client = work.clients.get_mut(&renderer_id)?;
            let mut discarded = Vec::new();
            let mut found = None;
            while let Some(decoded) = client.ready.pop_front() {
                if decoded.binding_gen == client.binding_gen {
                    client.active.remove(&decoded.key);
                }
                if decoded.binding_gen == expected_binding_gen && decoded.renderer_id == renderer_id {
                    found = Some(decoded);
                    break;
                }
                discarded.push(decoded);
            }
            (found, discarded)
        };
        if result.is_some() || !discarded.is_empty() {
            self.work.1.notify_all();
        }
        drop(discarded);
        result
    }

    fn pending(&self, renderer_id: u64) -> usize {
        self.work
            .0
            .lock()
            .unwrap()
            .clients
            .get(&renderer_id)
            .map_or(0, |c| c.active.len())
    }

    fn unregister(&self, renderer_id: u64) {
        let dropped = {
            let mut work = self.work.0.lock().unwrap();
            work.order.retain(|id| *id != renderer_id);
            work.clients.remove(&renderer_id).map(|c| c.ready)
        };
        drop(dropped);
        self.work.1.notify_all();
    }
}

impl Drop for SharedPool {
    fn drop(&mut self) {
        {
            let mut work = self.work.0.lock().unwrap();
            work.stopped = true;
            work.clients.clear();
            work.order.clear();
        }
        self.work.1.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Cancels queued and in-flight decode deliveries for `renderer_id` prior to `binding_gen`.
pub(crate) fn rebind_renderer(renderer_id: u64, binding_gen: u64) {
    if let Some(shared) = SHARED_POOL.get() {
        shared.rebind(renderer_id, binding_gen);
    }
}

/// Per-renderer client handle into the single process-wide [`SharedPool`].
pub(crate) struct Pool {
    shared: Arc<SharedPool>,
    renderer_id: u64,
}

impl Pool {
    pub fn new_for(renderer_id: u64, mailbox: Arc<Mailbox>, binding_gen: u64) -> Self {
        let shared = SharedPool::global();
        shared.register(renderer_id, mailbox, binding_gen);
        Self { shared, renderer_id }
    }

    #[cfg(test)]
    pub(crate) fn from_shared(
        shared: Arc<SharedPool>,
        renderer_id: u64,
        mailbox: Arc<Mailbox>,
        binding_gen: u64,
    ) -> Self {
        shared.register(renderer_id, mailbox, binding_gen);
        Self { shared, renderer_id }
    }

    #[cfg(test)]
    pub(crate) fn shared_arc(&self) -> &Arc<SharedPool> {
        &self.shared
    }

    pub fn rebind(&self, binding_gen: u64) {
        self.shared.rebind(self.renderer_id, binding_gen);
    }

    /// Requests are already sorted by visible area. Queued obsolete work is cancelled;
    /// in-progress decode calls finish, but their pixels are discarded when stale.
    pub fn schedule(&self, binding_gen: u64, requests: Vec<Request>) {
        self.shared.schedule(self.renderer_id, binding_gen, requests);
    }

    pub fn receive(&self, binding_gen: u64) -> Option<Decoded> {
        self.shared.receive(self.renderer_id, binding_gen)
    }

    pub fn pending(&self) -> usize {
        self.shared.pending(self.renderer_id)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.unregister(self.renderer_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::{Packet, Receive};

    fn test_pixels(tag: u8) -> Pixels {
        Pixels { width: 1, height: 1, bytes: vec![tag, tag, tag, 255], mips: Vec::new() }
    }

    fn make_req(renderer_id: u64, binding_gen: u64, key: &str, cost: u64) -> Request {
        Request {
            renderer_id,
            binding_gen,
            key: key.to_owned(),
            path: PathBuf::from(key),
            side: 64,
            frame: 0,
            video: false,
            cost,
            disk_mip: None,
        }
    }

    #[test]
    fn process_wide_pool_is_shared_with_2_to_6_threads_and_192_mib_budget() {
        assert_eq!(DECODE_BUDGET, 192 * 1024 * 1024);
        let m1 = Arc::new(Mailbox::default());
        let m2 = Arc::new(Mailbox::default());
        let p1 = Pool::new_for(next_renderer_id(), m1, 1);
        let p2 = Pool::new_for(next_renderer_id(), m2, 1);
        assert!(Arc::ptr_eq(p1.shared_arc(), p2.shared_arc()));
        assert!((2..=6).contains(&p1.shared_arc().thread_count()));
    }

    #[test]
    fn interleaved_a_frame_a_decode_b_rebind_a_completion_drops_stale_work() {
        #[derive(Default)]
        struct Gate {
            a_started: bool,
            release_a: bool,
            a_finished: bool,
            decoded_keys: Vec<(u64, String)>,
        }
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let decoder_gate = gate.clone();
        let decoder: DecoderFn = Arc::new(move |req: &Request| {
            let (lock, cv) = &*decoder_gate;
            if req.binding_gen == 1 && req.key == "img:shared@64#0" {
                let mut g = lock.lock().unwrap();
                g.a_started = true;
                cv.notify_all();
                while !g.release_a {
                    g = cv.wait(g).unwrap();
                }
                g.decoded_keys.push((req.binding_gen, req.key.clone()));
                g.a_finished = true;
                cv.notify_all();
                return Ok((test_pixels(0xAA), 1, 0.1));
            }
            let mut g = lock.lock().unwrap();
            g.decoded_keys.push((req.binding_gen, req.key.clone()));
            cv.notify_all();
            Ok((test_pixels(0xBB), 1, 0.1))
        });

        let shared = SharedPool::with_decoder(2, DECODE_BUDGET, decoder);
        let renderer_id = next_renderer_id();
        let mailbox = Arc::new(Mailbox::default());
        let gen_a = mailbox.rebind(1);
        let pool = Pool::from_shared(shared, renderer_id, mailbox.clone(), gen_a);

        // 1. Queue Board A frame and schedule two Board A decodes (first blocks in-flight;
        //    second waits behind the budget so it stays queued until B-rebind cancels it).
        assert!(mailbox.send_for(gen_a, vec![0xA1]).unwrap());
        pool.schedule(
            gen_a,
            vec![
                make_req(renderer_id, gen_a, "img:shared@64#0", 128 * 1024 * 1024),
                make_req(renderer_id, gen_a, "img:a_queued@64#0", 128 * 1024 * 1024),
            ],
        );

        // 2. Wait deterministically until A's decode is actively in-flight on a worker thread.
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            while !g.a_started {
                g = cv.wait(g).unwrap();
            }
        }

        // 3. Rebind to Board B while A's frame is still queued and A's decode is in-flight!
        let gen_b = mailbox.rebind(2);
        pool.rebind(gen_b);
        assert_eq!(pool.pending(), 0, "rebind must drop queued Board A decode accounting");

        // Late Board A frame and schedule are rejected/ignored.
        assert!(!mailbox.send_for(gen_a, vec![0xA2]).unwrap());
        pool.schedule(gen_a, vec![make_req(renderer_id, gen_a, "img:a_late@64#0", 4096)]);
        assert_eq!(pool.pending(), 0);

        // 4. Enqueue Board B frame and schedule Board B decode using the *same key* as A's in-flight decode.
        assert!(mailbox.send_for(gen_b, vec![0xB1]).unwrap());
        pool.schedule(gen_b, vec![make_req(renderer_id, gen_b, "img:shared@64#0", 4096)]);

        // 5. Release Board A's in-flight decode AFTER B-rebind!
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            g.release_a = true;
            cv.notify_all();
            while !g.a_finished {
                g = cv.wait(g).unwrap();
            }
        }

        // 6. Mailbox delivers ONLY Board B's packet, never Board A's.
        let Receive::Packets(packets) = mailbox.receive(Some(Duration::from_secs(2))) else {
            panic!("expected Board B packet");
        };
        assert_eq!(packets, vec![Packet { binding_gen: gen_b, bytes: vec![0xB1] }]);

        // 7. Wait deterministically for Board B's decode to land; Board A's completion must be dropped!
        let decoded = loop {
            if let Some(d) = pool.receive(gen_b) {
                break d;
            }
            let _ = mailbox.receive(Some(Duration::from_secs(2)));
        };
        assert_eq!(decoded.binding_gen, gen_b);
        assert_eq!(decoded.key, "img:shared@64#0");
        assert_eq!(decoded.result.unwrap().0.bytes[0], 0xBB, "must deliver Board B pixels, not stale Board A");
        assert!(pool.receive(gen_a).is_none());
        assert!(pool.receive(gen_b).is_none());
        assert_eq!(pool.pending(), 0);

        // Confirm queued A2 was cancelled before ever reaching the decoder.
        let g = gate.0.lock().unwrap();
        assert!(!g.decoded_keys.iter().any(|(_, k)| k == "img:a_queued@64#0"));
    }

    #[test]
    fn shared_pool_enforces_192_mib_budget_and_isolates_renderers() {
        #[derive(Default)]
        struct Gate {
            r1_started: bool,
            r2_started: bool,
            release_r1: bool,
        }
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let decoder_gate = gate.clone();
        let decoder: DecoderFn = Arc::new(move |req: &Request| {
            let (lock, cv) = &*decoder_gate;
            if req.key == "r1:heavy" {
                let mut g = lock.lock().unwrap();
                g.r1_started = true;
                cv.notify_all();
                while !g.release_r1 {
                    g = cv.wait(g).unwrap();
                }
            } else if req.key == "r2:heavy" {
                let mut g = lock.lock().unwrap();
                g.r2_started = true;
                cv.notify_all();
            }
            Ok((test_pixels(req.renderer_id as u8), 1, 0.1))
        });

        let shared = SharedPool::with_decoder(2, DECODE_BUDGET, decoder);
        let r1 = next_renderer_id();
        let r2 = next_renderer_id();
        let m1 = Arc::new(Mailbox::default());
        let m2 = Arc::new(Mailbox::default());
        let p1 = Pool::from_shared(shared.clone(), r1, m1.clone(), 1);
        let p2 = Pool::from_shared(shared.clone(), r2, m2.clone(), 1);

        // Schedule 120 MiB on r1 and 120 MiB on r2: total 240 MiB > 192 MiB budget.
        p1.schedule(1, vec![make_req(r1, 1, "r1:heavy", 120 * 1024 * 1024)]);
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            while !g.r1_started {
                g = cv.wait(g).unwrap();
            }
        }
        p2.schedule(1, vec![make_req(r2, 1, "r2:heavy", 120 * 1024 * 1024)]);
        // Verify r2 stays queued under the 192 MiB budget while r1 holds 120 MiB.
        assert!(!gate.0.lock().unwrap().r2_started);
        assert_eq!(p2.pending(), 1);

        // Releasing r1 frees the budget so r2 starts immediately.
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            g.release_r1 = true;
            cv.notify_all();
            while !g.r2_started {
                g = cv.wait(g).unwrap();
            }
        }

        // Even while r1 leaves its ready buffer full without draining, r2 receives its own decodes cleanly.
        let dec2 = loop {
            if let Some(d) = p2.receive(1) { break d; }
            let _ = m2.receive(Some(Duration::from_secs(2)));
        };
        assert_eq!(dec2.key, "r2:heavy");

        // Fill r1's ready buffer to MAX_READY_PER_CLIENT without draining and verify r2 still completes.
        p1.schedule(
            1,
            vec![
                make_req(r1, 1, "r1:fill0", 4096),
                make_req(r1, 1, "r1:fill1", 4096),
                make_req(r1, 1, "r1:fill2", 4096),
            ],
        );
        p2.schedule(1, vec![make_req(r2, 1, "r2:fast", 4096)]);
        let dec2_fast = loop {
            if let Some(d) = p2.receive(1) { break d; }
            let _ = m2.receive(Some(Duration::from_secs(2)));
        };
        assert_eq!(dec2_fast.key, "r2:fast");

        // Dropping r1 unregisters it cleanly without affecting r2.
        drop(p1);
        p2.schedule(1, vec![make_req(r2, 1, "r2:after_r1_drop", 4096)]);
        let dec2_after = loop {
            if let Some(d) = p2.receive(1) { break d; }
            let _ = m2.receive(Some(Duration::from_secs(2)));
        };
        assert_eq!(dec2_after.key, "r2:after_r1_drop");
        assert_eq!(p2.pending(), 0);
    }

    #[test]
    fn same_generation_rebind_keeps_in_flight_decodes_and_cancels_only_queued_ones() {
        // `Gpu::purge_images` rebinds at the *same* generation. A key already decoding must stay
        // `active`, or the next schedule decodes and uploads the same image a second time.
        #[derive(Default)]
        struct Gate {
            started: bool,
            release: bool,
            calls: Vec<String>,
        }
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let decoder_gate = gate.clone();
        let decoder: DecoderFn = Arc::new(move |req: &Request| {
            let (lock, cv) = &*decoder_gate;
            let mut g = lock.lock().unwrap();
            g.calls.push(req.key.clone());
            if req.key == "img:inflight@64#0" {
                g.started = true;
                cv.notify_all();
                // Bounded so a failed assertion in the test cannot leave this thread blocking the
                // pool's `Drop` join forever; the passing path is woken by the test.
                while !g.release {
                    g = cv.wait_timeout(g, Duration::from_secs(10)).unwrap().0;
                }
            }
            Ok((test_pixels(0xAA), 1, 0.1))
        });

        let shared = SharedPool::with_decoder(1, DECODE_BUDGET, decoder);
        let renderer_id = next_renderer_id();
        let mailbox = Arc::new(Mailbox::default());
        let pool = Pool::from_shared(shared.clone(), renderer_id, mailbox.clone(), 1);

        pool.schedule(1, vec![
            make_req(renderer_id, 1, "img:inflight@64#0", 128 * 1024 * 1024),
            make_req(renderer_id, 1, "img:queued@64#0", 128 * 1024 * 1024),
        ]);
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            while !g.started {
                g = cv.wait(g).unwrap();
            }
        }

        // Same-generation rebind drops the queued request but keeps the in-flight key.
        pool.rebind(1);
        assert_eq!(pool.pending(), 1, "the in-flight decode must stay accounted after a purge");
        // The purged frame asks for the same key again; it must not be decoded a second time.
        pool.schedule(1, vec![make_req(renderer_id, 1, "img:inflight@64#0", 4096)]);
        assert_eq!(pool.pending(), 1, "the in-flight key must not be queued a second time");

        // The decode that was already running serves the re-request, and only once.
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            g.release = true;
            cv.notify_all();
        }
        let decoded = loop {
            if let Some(d) = pool.receive(1) {
                break d;
            }
            mailbox.receive(Some(Duration::from_secs(2)));
        };
        assert_eq!(decoded.key, "img:inflight@64#0");
        assert_eq!(pool.pending(), 0);
        let calls = gate.0.lock().unwrap().calls.clone();
        assert_eq!(calls, vec!["img:inflight@64#0".to_string()], "one decode per key, queued work cancelled");
    }

    #[test]
    fn a_panicking_decoder_returns_an_error_and_frees_its_decode_budget() {
        // A corrupt image must not starve every window: the panic is caught and the budget released.
        let decoder: DecoderFn = Arc::new(|req: &Request| {
            if req.key == "img:corrupt" { panic!("corrupt image"); }
            Ok((test_pixels(0xCC), 1, 0.1))
        });
        let shared = SharedPool::with_decoder(1, DECODE_BUDGET, decoder);
        let renderer_id = next_renderer_id();
        let mailbox = Arc::new(Mailbox::default());
        let pool = Pool::from_shared(shared, renderer_id, mailbox.clone(), 1);

        // The panicking request uses the whole budget, so the next one only runs if it was released.
        pool.schedule(1, vec![make_req(renderer_id, 1, "img:corrupt", DECODE_BUDGET)]);
        let failed = loop {
            if let Some(d) = pool.receive(1) {
                break d;
            }
            mailbox.receive(Some(Duration::from_secs(2)));
        };
        let error = failed.result.err().expect("a panicking decoder must report an error");
        assert_eq!(error, "Image decoder panicked");

        pool.schedule(1, vec![make_req(renderer_id, 1, "img:after_panic", 4096)]);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let decoded = loop {
            if let Some(d) = pool.receive(1) {
                break Some(d);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            mailbox.receive(Some(Duration::from_millis(5)));
        };
        let decoded = decoded.expect("the decode budget must be released after a decoder panic");
        assert_eq!(decoded.key, "img:after_panic");
        assert_eq!(pool.pending(), 0);
    }

    #[test]
    fn cpu_allocation_pct_gates_active_worker_concurrency_and_unblocks_when_raised() {
        assert_eq!(worker_limit_for_pct(6, 100), 6);
        assert_eq!(worker_limit_for_pct(6, 50), 3);
        assert_eq!(worker_limit_for_pct(6, 10), 1);
        assert_eq!(worker_limit_for_pct(4, 25), 1);
        assert_eq!(worker_limit_for_pct(4, 50), 2);
        assert_eq!(worker_limit_for_pct(4, 0), 1);

        #[derive(Default)]
        struct Gate {
            in_flight: usize,
            peak: usize,
            started: usize,
            release_phase1: bool,
            release_phase2: bool,
        }
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let decoder_gate = gate.clone();
        let decoder: DecoderFn = Arc::new(move |req: &Request| {
            let (lock, cv) = &*decoder_gate;
            let mut g = lock.lock().unwrap();
            g.in_flight += 1;
            g.peak = g.peak.max(g.in_flight);
            g.started += 1;
            let phase2 = req.key.starts_with("p2:");
            cv.notify_all();
            while if phase2 { !g.release_phase2 } else { !g.release_phase1 } {
                g = cv.wait_timeout(g, Duration::from_secs(5)).unwrap().0;
            }
            g.in_flight -= 1;
            cv.notify_all();
            Ok((test_pixels(0x44), 1, 0.1))
        });

        let shared = SharedPool::with_decoder(4, DECODE_BUDGET, decoder);
        // Cap 4 threads to 25% -> 1 active worker at a time.
        shared.set_cpu_allocation_pct(25);
        assert_eq!(shared.max_active_workers(), 1);

        let r1 = next_renderer_id();
        let r2 = next_renderer_id();
        let m1 = Arc::new(Mailbox::default());
        let m2 = Arc::new(Mailbox::default());
        let p1 = Pool::from_shared(shared.clone(), r1, m1.clone(), 1);
        let p2 = Pool::from_shared(shared.clone(), r2, m2.clone(), 1);

        // Two distinct renderers bypass MAX_READY_PER_CLIENT so all 4 threads would run if ungated.
        p1.schedule(1, vec![make_req(r1, 1, "p1:a", 4096), make_req(r1, 1, "p1:b", 4096)]);
        p2.schedule(1, vec![make_req(r2, 1, "p1:c", 4096), make_req(r2, 1, "p1:d", 4096)]);

        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            while g.started < 1 {
                g = cv.wait(g).unwrap();
            }
            assert_eq!(g.in_flight, 1);
            assert_eq!(g.peak, 1);
            // Raising to 50% (limit = 2) wakes a second worker while the first is still blocked.
            drop(g);
            shared.set_cpu_allocation_pct(50);
            assert_eq!(shared.max_active_workers(), 2);
            let mut g = lock.lock().unwrap();
            while g.started < 2 {
                g = cv.wait(g).unwrap();
            }
            assert_eq!(g.in_flight, 2);
            assert_eq!(g.peak, 2);
            g.release_phase1 = true;
            cv.notify_all();
        }

        // Drain all 4 jobs across both renderers.
        let mut drained = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while drained < 4 && std::time::Instant::now() < deadline {
            while p1.receive(1).is_some() { drained += 1; }
            while p2.receive(1).is_some() { drained += 1; }
            if drained < 4 {
                let _ = m1.receive(Some(Duration::from_millis(5)));
                let _ = m2.receive(Some(Duration::from_millis(5)));
            }
        }
        assert_eq!(drained, 4);
        assert_eq!(shared.active_workers(), 0);
        assert_eq!(gate.0.lock().unwrap().peak, 2, "peak concurrency must never exceed the 50% cap of 2");
    }

    #[test]
    fn decode_request_populates_and_reuses_disk_mip_cache() {
        let root = std::env::temp_dir().join(format!("ref-canvas-disk-mip-worker-{}", std::process::id()));
        let hash = "d".repeat(64);
        let blob_path = root.join("bd").join("blobs").join(&hash);
        std::fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
        let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 140, 220, 255]));
        img.save_with_format(&blob_path, image::ImageFormat::Png).unwrap();
        let mip_path = crate::assets::disk_mip_path(&root, Some("bd"), &hash, 8).expect("valid disk mip path");
        assert!(!mip_path.exists());

        let req = Request {
            renderer_id: 1,
            binding_gen: 1,
            key: format!("{hash}@8#0"),
            path: blob_path.clone(),
            side: 8,
            frame: 0,
            video: false,
            cost: 1024,
            disk_mip: Some(mip_path.clone()),
        };
        let (first, count1, _) = decode_request(&req).expect("first decode populates disk mip");
        assert_eq!((first.width, first.height, count1), (8, 8, 1));
        assert!(mip_path.is_file(), "disk mip must be written under boards/<id>/mips/");

        // Remove the source blob: second decode must hit the disk mip cache directly.
        std::fs::remove_file(&blob_path).unwrap();
        let (cached, count2, _) = decode_request(&req).expect("second decode hits disk mip cache");
        assert_eq!((cached.width, cached.height, count2), (8, 8, 1));
        assert_eq!(cached.bytes, first.bytes);
        let _ = std::fs::remove_dir_all(&root);
    }
}

//! Opt-in startup milestones (`MIREF_TIMING=1`): `MIREF_TIMING <name> <ms>` on stderr, measured from
//! `start()`. With the variable unset every hook is one relaxed atomic load.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);
static SEEN: AtomicU32 = AtomicU32::new(0);

pub const BOARD_OPENED: u32 = 1;
pub const FIRST_FRAME: u32 = 2;
pub const ALL_VISIBLE: u32 = 4;

/// Call first thing in `main`.
pub fn start() {
    let now = Instant::now();
    if std::env::var_os("MIREF_TIMING").is_some_and(|v| v == "1") {
        let _ = EPOCH.set(now);
        ON.store(true, Ordering::Relaxed);
    }
}

#[inline]
pub fn enabled() -> bool { ON.load(Ordering::Relaxed) }

/// Whether `milestone` was already printed.
pub fn seen(milestone: u32) -> bool { SEEN.load(Ordering::Relaxed) & milestone != 0 }

/// Prints a milestone once. `all_visible` ends the process when `MIREF_TIMING_EXIT=1`.
pub fn mark(milestone: u32) {
    if !enabled() || SEEN.fetch_or(milestone, Ordering::Relaxed) & milestone != 0 { return; }
    let name = match milestone { BOARD_OPENED => "board_opened", FIRST_FRAME => "first_frame", _ => "all_visible" };
    let ms = EPOCH.get().map_or(0., |t| t.elapsed().as_secs_f64() * 1000.);
    eprintln!("MIREF_TIMING {name} {ms:.1}");
    if milestone == ALL_VISIBLE && std::env::var_os("MIREF_TIMING_EXIT").is_some_and(|v| v == "1") {
        std::process::exit(0);
    }
}

/// Opt-in frame timing (`MIREF_FRAME_LOG=1`): named samples in milliseconds from any thread, printed
/// every 2 s as `MIREF_FRAME <name> n p50 p95 max` on stderr. Off, every hook is one relaxed load.
pub mod frame {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    static ON: AtomicBool = AtomicBool::new(false);
    struct Log { since: Option<Instant>, samples: Vec<(&'static str, Vec<f32>)> }
    static LOG: Mutex<Log> = Mutex::new(Log { since: None, samples: Vec::new() });

    /// Reads `MIREF_FRAME_LOG`; call once at startup.
    pub fn start() {
        if std::env::var_os("MIREF_FRAME_LOG").is_some_and(|v| v == "1") { ON.store(true, Ordering::Relaxed); }
    }
    #[inline]
    pub fn enabled() -> bool { ON.load(Ordering::Relaxed) }

    /// Adds one sample; prints and resets the window once 2 s have passed.
    pub fn record(name: &'static str, ms: f64) {
        if !enabled() { return; }
        let mut log = LOG.lock().unwrap();
        let now = Instant::now();
        let since = *log.since.get_or_insert(now);
        match log.samples.iter_mut().find(|(n, _)| *n == name) {
            Some((_, v)) => v.push(ms as f32),
            None => log.samples.push((name, vec![ms as f32])),
        }
        if now.duration_since(since) < Duration::from_secs(2) { return; }
        let window = now.duration_since(since).as_secs_f64();
        let mut out = String::new();
        for (name, v) in log.samples.iter_mut().filter(|(_, v)| !v.is_empty()) {
            v.sort_by(f32::total_cmp);
            let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
            out.push_str(&format!("MIREF_FRAME {name:<14} n={:<4} ({:>5.1}/s) p50={:>6.2} p95={:>6.2} max={:>6.2}\n",
                v.len(), v.len() as f64 / window, at(0.5), at(0.95), v[v.len() - 1]));
            v.clear();
        }
        log.since = Some(now);
        drop(log);
        eprint!("{out}MIREF_FRAME --\n");
    }

    /// Records the time from creation to drop under `name`.
    pub struct Span(&'static str, Option<Instant>);
    pub fn span(name: &'static str) -> Span { Span(name, enabled().then(Instant::now)) }
    impl Span {
        /// Time since the span began, when logging.
        pub fn elapsed(&self) -> Option<std::time::Duration> { self.1.map(|t| t.elapsed()) }
    }
    impl Drop for Span {
        fn drop(&mut self) { if let Some(t) = self.1 { record(self.0, t.elapsed().as_secs_f64() * 1000.); } }
    }

    /// Records the gap since the previous call that passed the same `last` slot.
    pub fn interval(name: &'static str, last: &Mutex<Option<Instant>>) {
        if !enabled() { return; }
        let now = Instant::now();
        if let Some(prev) = last.lock().unwrap().replace(now) { record(name, now.duration_since(prev).as_secs_f64() * 1000.); }
    }
}

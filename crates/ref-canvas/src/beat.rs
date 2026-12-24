//! The display's refresh beat, for even animation.
//!
//! A frame can appear only on a refresh. One shown "when it is due" lands on the refresh before or after, as wake-ups
//! happen to fall, and a steady 30 fps file shows gaps of 17, 33 and 50 ms. So a frame is given to the refresh nearest to
//! its due time and drawn right after the one before.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Beat {
    /// A refresh a moment ago.
    pub(crate) tick: Instant,
    pub(crate) period: Duration,
}

/// Room after a refresh before the next frame is drawn: the refresh time is known to a fraction of this.
const MARGIN: Duration = Duration::from_millis(1);

impl Beat {
    /// The first refresh after `now`.
    pub(crate) fn next(&self, now: Instant) -> Instant {
        let since = now.saturating_duration_since(self.tick).as_secs_f64();
        self.tick + self.period.mul_f64((since / self.period.as_secs_f64()).floor() + 1.0)
    }

    /// The refresh nearest to `at`.
    fn nearest(&self, at: Instant) -> Instant {
        let after = self.next(at);
        if after - at > self.period / 2 { after - self.period } else { after }
    }
}

/// Whether the frame due at `due` is the one to draw now.
pub(crate) fn is_due(due: Instant, beat: Option<Beat>, now: Instant) -> bool {
    beat.map_or(now >= due, |beat| due <= beat.next(now) + beat.period / 2)
}

/// How long to sleep until the frame due at `due` is drawn.
pub(crate) fn sleep_until(due: Instant, beat: Option<Beat>, now: Instant) -> Duration {
    let at = beat.map_or(due, |beat| beat.nearest(due) - beat.period + MARGIN);
    at.saturating_duration_since(now)
}

/// When the frame after the one that was due at `due` is due. The schedule is the file's own, so a late wake-up is made
/// up for; after a real stall it starts over instead of racing through the missed frames. A frame time within a percent
/// of whole refreshes takes exactly those: the two would drift apart and skip a beat every few seconds.
pub(crate) fn next_due(due: Instant, delay: f64, rate: f64, now: Instant, beat: Option<Beat>) -> Instant {
    let mut step = Duration::from_secs_f64((delay / rate).max(0.01));
    let mut due = due;
    if let Some(beat) = beat {
        let refreshes = (step.as_secs_f64() / beat.period.as_secs_f64()).round();
        let whole = beat.period.mul_f64(refreshes);
        if refreshes >= 1.0 && whole.abs_diff(step) < step / 100 {
            step = whole;
            due = beat.nearest(due);
        }
    }
    if now < due + step { due + step } else { now + step }
}

/// Holds the beat of the display its window is on while an animation plays; costs nothing otherwise.
#[derive(Default)]
pub(crate) struct Follower { on: Option<source::Source> }

impl Follower {
    /// `display`: the system's id of the display; 0 when unknown.
    pub(crate) fn follow(&mut self, on: bool, display: u32) {
        match &self.on {
            Some(source) if on && source.display == display => {}
            None if !on => {}
            _ => {
                self.on = None;
                self.on = on.then(|| source::Source::new(display));
            }
        }
    }

    pub(crate) fn beat(&self) -> Option<Beat> {
        self.on.as_ref()?.beat().filter(|beat| {
            (Duration::from_millis(3)..Duration::from_millis(50)).contains(&beat.period)
                && beat.tick.elapsed() < Duration::from_millis(200)
        })
    }
}

#[cfg(target_os = "macos")]
mod source {
    use super::Beat;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type Callback = extern "C" fn(*mut c_void, *const c_void, *const c_void, u64, *mut u64, *mut c_void) -> i32;
    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVDisplayLinkCreateWithActiveCGDisplays(link: *mut *mut c_void) -> i32;
        fn CVDisplayLinkCreateWithCGDisplay(display: u32, link: *mut *mut c_void) -> i32;
        fn CVDisplayLinkSetOutputCallback(link: *mut c_void, callback: Callback, context: *mut c_void) -> i32;
        fn CVDisplayLinkStart(link: *mut c_void) -> i32;
        fn CVDisplayLinkStop(link: *mut c_void) -> i32;
        fn CVDisplayLinkRelease(link: *mut c_void);
        fn CVDisplayLinkGetActualOutputVideoRefreshPeriod(link: *mut c_void) -> f64;
    }

    type Tick = Mutex<Option<Instant>>;
    /// One per display ever followed, never freed: a last callback may still run while its link stops.
    static TICKS: Mutex<Option<HashMap<u32, &'static Tick>>> = Mutex::new(None);

    extern "C" fn tick(_: *mut c_void, _: *const c_void, _: *const c_void, _: u64, _: *mut u64, context: *mut c_void) -> i32 {
        // SAFETY: `context` is a leaked `Tick` (see `Source::new`).
        if let Ok(mut tick) = unsafe { &*context.cast::<Tick>() }.lock() { *tick = Some(Instant::now()); }
        0
    }

    /// A running display link; null when the display has none.
    pub(super) struct Source { pub(super) display: u32, link: *mut c_void, tick: &'static Tick }
    // SAFETY: Core Video allows its calls from any thread.
    unsafe impl Send for Source {}

    impl Source {
        pub(super) fn new(display: u32) -> Self {
            let tick_of = *TICKS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default()
                .entry(display).or_insert_with(|| Box::leak(Box::default()));
            let mut link = ptr::null_mut();
            // SAFETY: the link is checked before use, and its context lives as long as the process.
            unsafe {
                let made = if display == 0 { CVDisplayLinkCreateWithActiveCGDisplays(&mut link) }
                    else { CVDisplayLinkCreateWithCGDisplay(display, &mut link) };
                if made != 0 { link = ptr::null_mut(); }
                if !link.is_null() {
                    CVDisplayLinkSetOutputCallback(link, tick, ptr::from_ref(tick_of).cast_mut().cast());
                    CVDisplayLinkStart(link);
                }
            }
            Self { display, link, tick: tick_of }
        }

        pub(super) fn beat(&self) -> Option<Beat> {
            if self.link.is_null() { return None; }
            // SAFETY: a live link.
            let period = unsafe { CVDisplayLinkGetActualOutputVideoRefreshPeriod(self.link) };
            let tick = (*self.tick.lock().ok()?)?;
            (period.is_finite() && period > 0.0 && period < 1.0)
                .then(|| Beat { tick, period: Duration::from_secs_f64(period) })
        }
    }

    impl Drop for Source {
        fn drop(&mut self) {
            if self.link.is_null() { return; }
            // SAFETY: a live link, not used after this.
            unsafe { CVDisplayLinkStop(self.link); CVDisplayLinkRelease(self.link); }
        }
    }
}

#[cfg(target_os = "windows")]
mod source {
    use super::Beat;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    pub(super) struct Source { pub(super) display: u32 }
    impl Source {
        pub(super) fn new(display: u32) -> Self { Self { display } }

        /// The desktop compositor's last refresh.
        pub(super) fn beat(&self) -> Option<Beat> {
            let mut info = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
            let (mut counter, mut frequency) = (0i64, 0i64);
            // SAFETY: all three fill in values of the sizes they are given.
            unsafe {
                DwmGetCompositionTimingInfo(HWND::default(), &mut info).ok()?;
                QueryPerformanceCounter(&mut counter).ok()?;
                QueryPerformanceFrequency(&mut frequency).ok()?;
            }
            let now = Instant::now();
            let (vblank, period) = (info.qpcVBlank, info.qpcRefreshPeriod);
            if frequency <= 0 || period == 0 { return None; }
            let period = Duration::from_secs_f64(period as f64 / frequency as f64);
            // The reported refresh may lie a little ahead; step back to one that was.
            let mut behind = (counter as f64 - vblank as f64) / frequency as f64;
            while behind < 0.0 { behind += period.as_secs_f64().max(1e-3); }
            Some(Beat { tick: now.checked_sub(Duration::from_secs_f64(behind))?, period })
        }
    }
}

#[cfg(target_os = "linux")]
mod source {
    pub(super) struct Source { pub(super) display: u32 }
    impl Source {
        pub(super) fn new(display: u32) -> Self { Self { display } }
        pub(super) fn beat(&self) -> Option<super::Beat> { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refreshes on which frames appear, for wake-ups up to 3 ms late: `phase` is where in a refresh the file started.
    fn shown(delay: f64, phase: f64, with_beat: bool) -> Vec<i64> {
        let start = Instant::now() + Duration::from_secs(1);
        let period = 1.0 / 60.0;
        let beat = Beat { tick: start, period: Duration::from_secs_f64(period) };
        let used = with_beat.then_some(beat);
        let mut due = start + Duration::from_secs_f64(phase);
        let mut now = start;
        let mut out = Vec::new();
        for i in 0..200u32 {
            let late = Duration::from_micros(u64::from(i * 7919 % 3000));
            now = now + sleep_until(due, used, now) + late;
            assert!(is_due(due, used, now));
            // Drawing takes 2 ms; the picture appears on the refresh after that.
            out.push(((now + Duration::from_millis(2)).duration_since(start).as_secs_f64() / period).ceil() as i64);
            due = next_due(due, delay, 1.0, now, used);
        }
        out
    }

    fn gaps(refreshes: &[i64]) -> std::collections::BTreeSet<i64> {
        refreshes.windows(2).skip(2).map(|w| w[1] - w[0]).collect()
    }

    #[test]
    fn a_30_fps_file_shows_every_second_refresh_wherever_it_started() {
        for step in 0..20 {
            let phase = f64::from(step) / 20.0 / 60.0;
            assert_eq!(gaps(&shown(1.0 / 30.0, phase, true)), [2].into(), "phase {phase}");
            assert_eq!(gaps(&shown(1.0 / 60.0, phase, true)), [1].into(), "phase {phase}");
        }
        assert!((0..20).any(|s| gaps(&shown(1.0 / 30.0, f64::from(s) / 1200.0, false)).len() > 1), "uneven without the beat");
    }

    #[test]
    fn an_odd_rate_keeps_its_speed() {
        // 25 fps on 60 Hz: 2 or 3 refreshes, 25 frames a second.
        let seen = shown(0.04, 0.003, true);
        assert_eq!(gaps(&seen), [2, 3].into());
        let seconds = (seen[199] - seen[0]) as f64 / 60.0;
        assert!((199.0 / seconds - 25.0).abs() < 0.2);
    }

    #[test]
    fn a_late_wake_up_does_not_slow_a_gif_down() {
        let start = Instant::now();
        let (mut due, mut shown) = (start, 0);
        while due < start + Duration::from_secs(1) {
            due = next_due(due, 0.02, 1.0, due + Duration::from_millis(5), None);
            shown += 1;
        }
        assert_eq!(shown, 50);
        let stalled = due + Duration::from_secs(3);
        assert_eq!(next_due(due, 0.02, 1.0, stalled, None), stalled + Duration::from_millis(20), "no race after a stall");
    }

    #[test]
    fn the_display_beats_while_followed() {
        let mut follower = Follower::default();
        assert!(follower.beat().is_none());
        follower.follow(true, 0);
        std::thread::sleep(Duration::from_millis(300));
        // A machine without a display has none; the schedule then goes by the clock.
        if let Some(beat) = follower.beat() { println!("refresh every {:?}", beat.period); }
        follower.follow(false, 0);
        assert!(follower.beat().is_none());
    }
}

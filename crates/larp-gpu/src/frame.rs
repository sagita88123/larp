//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    /// Unclamped interval requested by the title (`SetFrameIntervalX`).
    title_interval: Duration,
    /// Effective pacing interval after honoring high-refresh / uncapped `frame_rate`.
    interval: Duration,
    /// Per event kind (origin, vblank, flip): the monotonic deadline of the
    /// last wait that completed without timing out. Re-anchored to `now` when
    /// a frame overruns `interval`, avoiding tick-boundary sawtooth jitter.
    deadlines: [Option<Instant>; 3],
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Configured frame-rate target (`u32::MAX` = unset, `0` = uncapped, `> 0` = FPS).
static TARGET_FPS: AtomicU32 = AtomicU32::new(u32::MAX);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn effective_interval(title_interval: Duration, target_fps: Option<u32>) -> Duration {
    match target_fps {
        None => title_interval,
        Some(0) => Duration::ZERO,
        Some(fps) => title_interval.min(Duration::from_micros(1_000_000 / u64::from(fps))),
    }
}

fn configured_target_fps() -> Option<u32> {
    match TARGET_FPS.load(Ordering::Relaxed) {
        u32::MAX => std::env::var("LARP_FRAME_RATE")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok()),
        fps => Some(fps),
    }
}

/// Updates the frame pacer's target FPS from `frame_rate` settings (`0` = uncapped,
/// `None` = follow the title's `SetFrameIntervalX` unmodified) so Xbox's 60 Hz
/// display interval never silently caps high-refresh PC play.
pub fn set_target_fps(fps: Option<u32>) {
    TARGET_FPS.store(fps.unwrap_or(u32::MAX), Ordering::Relaxed);
    if let Some(c) = clock().as_mut() {
        c.interval = effective_interval(c.title_interval, configured_target_fps());
    }
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let title_interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let interval = effective_interval(title_interval, configured_target_fps());
    tracing::info!(?title_interval, ?interval, "frame interval: asked by the title");
    *clock() = Some(Clock {
        start: Instant::now(),
        title_interval,
        interval,
        deadlines: [None; 3],
    });
    S_OK
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

fn kind_index(kind: u32) -> usize {
    (kind as usize).min(2)
}

/// Computes the wait duration and updated deadline for a monotonic frame pacer.
///
/// - When the caller arrives before `target`, sleeps until `target` (zero-drift
///   periodic cadence) unless `wait > limit` (a poll that times out without
///   advancing the deadline).
/// - When the caller arrives at or after `target` (an over-budget frame),
///   returns immediately (`Duration::ZERO`) and re-anchors the deadline to
///   `now` so the next fast frame paces cleanly to `now + interval` instead of
///   firing early and inducing alternating short/long sawtooth jitter.
fn pace_deadline(
    last_deadline: Option<Instant>,
    start: Instant,
    now: Instant,
    interval: Duration,
    limit: Duration,
) -> (Duration, Option<Instant>, bool) {
    let target = last_deadline.unwrap_or(start) + interval;
    if now >= target {
        (Duration::ZERO, Some(now), false)
    } else {
        let wait = target - now;
        if wait > limit {
            (limit, None, true)
        } else {
            (wait, Some(target), false)
        }
    }
}

/// Returns `(wait, interval, timed_out)` for event `kind` with timeout `limit`,
/// advancing `kind`'s monotonic deadline when the wait does not time out.
fn next_wait(kind: u32, limit: Duration) -> (Duration, Duration, bool) {
    let mut clock = clock();
    let now = Instant::now();
    let c = clock.get_or_insert_with(|| {
        let interval = effective_interval(SIXTIETH, configured_target_fps());
        Clock {
            start: now,
            title_interval: SIXTIETH,
            interval,
            deadlines: [None; 3],
        }
    });
    let idx = kind_index(kind);
    let interval = c.interval;
    let (wait, next_deadline, timed_out) = pace_deadline(c.deadlines[idx], c.start, now, interval, limit);
    if let Some(deadline) = next_deadline {
        c.deadlines[idx] = Some(deadline);
    }
    (wait, interval, timed_out)
}
/// Spin tail for hybrid high-resolution frame pacing: wake the OS waitable
/// timer slightly early and spin the last ~350 µs so 60/90/120+ FPS pacing
/// lands within tens of microseconds without wasting CPU during the wait.
const SPIN_MARGIN: Duration = Duration::from_micros(350);

/// Per-thread Windows high-resolution waitable timer, created once per waiting
/// thread and closed on thread exit.
#[cfg(windows)]
struct HighResTimer(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for HighResTimer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle owned by this wrapper.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(windows)]
impl HighResTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: null security attributes and unnamed timer.
        let mut h = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if h.is_null() {
            // Fallback on older Windows / Wine without HIGH_RESOLUTION support.
            // SAFETY: null security attributes and unnamed timer.
            h = unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), 0, TIMER_ALL_ACCESS) };
        }
        (!h.is_null()).then_some(Self(h))
    }

    fn wait_for(&self, duration: Duration) -> bool {
        use windows_sys::Win32::System::Threading::{INFINITE, SetWaitableTimer, WaitForSingleObject};
        let ticks_100ns = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks_100ns;
        // SAFETY: owned live waitable timer handle and valid stack due_time pointer.
        let ok = unsafe { SetWaitableTimer(self.0, &due_time, 0, None, std::ptr::null(), 0) };
        if ok == 0 {
            return false;
        }
        // SAFETY: owned live waitable timer handle.
        unsafe { WaitForSingleObject(self.0, INFINITE) == 0 }
    }
}

/// Sleeps for `duration` with sub-millisecond accuracy using a per-thread
/// Windows `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` timer plus a short final
/// spin tail, avoiding the ~1–15.6 ms jitter of plain `std::thread::sleep`.
fn pace_sleep(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    let deadline = Instant::now() + duration;
    if let Some(sleep_for) = duration.checked_sub(SPIN_MARGIN).filter(|d| !d.is_zero()) {
        #[cfg(windows)]
        {
            thread_local! {
                static TIMER: Option<HighResTimer> = HighResTimer::new();
            }
            let slept = TIMER.with(|t| t.as_ref().is_some_and(|timer| timer.wait_for(sleep_for)));
            if !slept {
                std::thread::sleep(sleep_for);
            }
        }
        #[cfg(not(windows))]
        std::thread::sleep(sleep_for);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let (wait, interval, timed_out) = next_wait(kind, limit);
    // A poll: its time is up before the clock's next deadline can come.
    let _timed = crate::framewaits::call(if limit < interval {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    crate::framewaits::slept(wait.as_micros() as u64);
    pace_sleep(wait);
    let hr = if timed_out { TIMEOUT } else { S_OK };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pace_sleep_zero_returns_immediately() {
        let start = Instant::now();
        pace_sleep(Duration::ZERO);
        assert!(start.elapsed() < Duration::from_millis(5));
    }

    #[test]
    fn pace_sleep_short_and_frame_interval_do_not_undershoot() {
        let short = Duration::from_micros(200);
        let t0 = Instant::now();
        pace_sleep(short);
        assert!(t0.elapsed() >= short);

        // ~11.1 ms (90 FPS frame period): verify timer reaches target without gross overshoot.
        let target = Duration::from_millis(5);
        let t1 = Instant::now();
        pace_sleep(target);
        let elapsed = t1.elapsed();
        assert!(elapsed >= target, "undershot: {elapsed:?} < {target:?}");
        assert!(elapsed < Duration::from_millis(30), "excessive overshoot: {elapsed:?}");
    }

    #[test]
    fn monotonic_pacer_avoids_sawtooth_after_late_frames() {
        let start = Instant::now();
        let interval = Duration::from_micros(16_667);
        let blocking = Duration::from_secs(1);

        // Steady under-budget frames hold exact zero-drift cadence.
        let (w1, d1, to1) = pace_deadline(None, start, start + Duration::from_millis(12), interval, blocking);
        assert!(!to1);
        assert_eq!(w1, Duration::from_micros(4_667));
        let d1 = d1.unwrap();
        assert_eq!(d1, start + interval);

        // An over-budget frame (22 ms) returns immediately and re-anchors to `now`.
        let late_now = d1 + Duration::from_millis(22);
        let (w2, d2, to2) = pace_deadline(Some(d1), start, late_now, interval, blocking);
        assert!(!to2);
        assert_eq!(w2, Duration::ZERO);
        let d2 = d2.unwrap();
        assert_eq!(d2, late_now);

        // The next fast frame (12 ms after the late frame) paces cleanly to `interval`
        // instead of firing early and creating alternating short/long sawtooth jitter.
        let fast_now = d2 + Duration::from_millis(12);
        let (w3, d3, to3) = pace_deadline(Some(d2), start, fast_now, interval, blocking);
        assert!(!to3);
        assert_eq!(w3, Duration::from_micros(4_667));
        assert_eq!(d3.unwrap(), d2 + interval);

        // A zero-timeout poll before the next deadline times out without advancing the deadline.
        let (wp, dp, top) = pace_deadline(d3, start, d3.unwrap() + Duration::from_millis(5), interval, Duration::ZERO);
        assert!(top);
        assert_eq!(wp, Duration::ZERO);
        assert!(dp.is_none());
    }

    #[test]
    fn effective_interval_respects_high_or_uncapped_frame_rate() {
        assert_eq!(effective_interval(SIXTIETH, None), SIXTIETH);
        assert_eq!(effective_interval(SIXTIETH, Some(30)), SIXTIETH);
        assert_eq!(effective_interval(SIXTIETH, Some(60)), Duration::from_micros(16_666));
        assert_eq!(effective_interval(SIXTIETH, Some(90)), Duration::from_micros(11_111));
        assert_eq!(effective_interval(SIXTIETH, Some(120)), Duration::from_micros(8_333));
        assert_eq!(effective_interval(SIXTIETH, Some(0)), Duration::ZERO);
    }
}

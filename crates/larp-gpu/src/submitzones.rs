//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

const PLACE_COUNT: usize = 50;
pub(crate) const RECORD_LOCK: usize = 27;
pub(crate) const RECORD_BODY: usize = 28;
pub(crate) const HEAP_BUFFERS: usize = 29;
pub(crate) const COMPUTE_BIND: usize = 30;
pub(crate) const INDIRECT_PREP: usize = 31;
pub(crate) const INDIRECT_BIND: usize = 32;
pub(crate) const HEAP_REFRESH: usize = 33;
pub(crate) const BIND_PIPE: usize = 34;
pub(crate) const BIND_TABLES: usize = 35;
pub(crate) const BIND_SHIFTS: usize = 36;
pub(crate) const BIND_ROOTS: usize = 37;
pub(crate) const PREP_INPUTS: usize = 38;
pub(crate) const STAND_FAST: usize = 39;
pub(crate) const STAND_WORK: usize = 40;
pub(crate) const STAND_MOVED: usize = 41;
pub(crate) const STAND_BUILD: usize = 42;
pub(crate) const STAND_CARRY: usize = 43;
pub(crate) const LIST_EXEC: usize = 44;
pub(crate) const DRAW_BIND: usize = 45;
pub(crate) const LIST_RESET: usize = 46;
pub(crate) const SET_TARGETS: usize = 47;
pub(crate) const STAND_PERS: usize = 48;
pub(crate) const STATE_CLEAR: usize = 49;
static PLACE_US: [std::sync::atomic::AtomicU64; PLACE_COUNT] = [const { std::sync::atomic::AtomicU64::new(0) }; PLACE_COUNT];
static PLACE_MAX_US: [std::sync::atomic::AtomicU64; PLACE_COUNT] = [const { std::sync::atomic::AtomicU64::new(0) }; PLACE_COUNT];
static PLACE_CALLS: [std::sync::atomic::AtomicU64; PLACE_COUNT] = [const { std::sync::atomic::AtomicU64::new(0) }; PLACE_COUNT];
static TOTAL_SUBMITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PREV_DRAWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PREV_SUBMITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SLOW_LOGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SLOW_RECORD_LOGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAST_TICK_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MAX_TICK_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TICK_SUM_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TICK_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    static TICK_STARTED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn tick_begin() {
    if crate::cardzones::times() {
        TICK_STARTED.with(|c| c.set(Some(std::time::Instant::now())));
    }
}

pub(crate) fn tick_end() {
    if !crate::cardzones::times() {
        return;
    }
    if let Some(started) = TICK_STARTED.with(|c| c.take()) {
        let us = started.elapsed().as_micros() as u64;
        LAST_TICK_US.store(us, std::sync::atomic::Ordering::Relaxed);
        MAX_TICK_US.fetch_max(us, std::sync::atomic::Ordering::Relaxed);
        TICK_SUM_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
        TICK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
pub(crate) static HB_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_SPANS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_OWNED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_REBUILDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_SCAN_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_LOOP_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_REBUILD_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_BATCH_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HB_WHY: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
pub(crate) static SB_STATS: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

fn place_index(place: Place) -> (usize, &'static str) {
    match place {
        Place::Lock => (0, "Lock"),
        Place::Plan => (1, "Plan"),
        Place::Blocked => (2, "Blocked"),
        Place::Sweep => (3, "Sweep"),
        Place::Begin => (4, "Begin"),
        Place::AskOnce => (5, "AskOnce"),
        Place::Steps => (6, "Steps"),
        Place::Preludes => (7, "Preludes"),
        Place::Flush => (8, "Flush"),
        Place::Snapshots => (9, "Snapshots"),
        Place::PiecesSend => (10, "PiecesSend"),
        Place::TextureSend => (11, "TextureSend"),
        Place::SmallSend => (12, "SmallSend"),
        Place::CardBefore => (13, "CardBefore"),
        Place::Execute => (14, "Execute"),
        Place::After => (15, "After"),
        Place::Sync => (16, "Sync"),
        Place::Queue => (17, "Queue"),
        Place::Join => (18, "Join"),
        Place::Most => (19, "Most"),
        Place::Land => (20, "Land"),
        Place::Release => (21, "Release"),
        Place::Present => (22, "Present"),
        Place::Signal => (23, "Signal"),
        Place::Wait => (24, "Wait"),
        Place::FrameWait => (25, "FrameWait"),
    }
}

const PLACE_NAMES: [&str; PLACE_COUNT] = [
    "Lock", "Plan", "Blocked", "Sweep", "Begin", "AskOnce", "Steps", "Preludes", "Flush",
    "Snapshots", "PiecesSend", "TextureSend", "SmallSend", "CardBefore", "Execute", "After",
    "Sync", "Queue", "Join", "Most", "Land", "Release", "Present", "Signal", "Wait",
    "FrameWait", "HostCall", "RecordLock", "RecordBody", "HeapBuffers", "ComputeBind",
    "IndirectPrep", "IndirectBind", "HeapRefresh", "BindPipe", "BindTables", "BindShifts",
    "BindRoots", "PrepInputs", "StandFast", "StandWork", "StandMoved", "StandBuild",
    "StandCarry", "ListExec", "DrawBind", "ListReset", "SetTargets", "StandPers",
    "StateClear",
];

thread_local! {
    static ACTIVE_TIMING: std::cell::Cell<Option<(usize, u64, std::time::Instant)>> = const { std::cell::Cell::new(None) };
}

fn record_sample(idx: usize, us: u64) {
    PLACE_US[idx].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    PLACE_CALLS[idx].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    PLACE_MAX_US[idx].fetch_max(us, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn add_sample(idx: usize, us: u64) {
    record_sample(idx, us);
}

pub(crate) fn slow_record(loc: &'static std::panic::Location<'static>, us: u64) {
    let count = SLOW_RECORD_LOGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if count < 5 {
        tracing::info!(
            "slow record (LARP_CARD_TIMES): {}:{}:{} took {:.2}ms",
            loc.file(),
            loc.line(),
            loc.column(),
            us as f64 / 1000.0,
        );
    }
}

pub(crate) fn on_present(dt_us: u32, drawn: u64) {
    if !crate::cardzones::times() {
        return;
    }
    let submits_now = TOTAL_SUBMITS.load(std::sync::atomic::Ordering::Relaxed);
    let prev_drawn = PREV_DRAWN.swap(drawn, std::sync::atomic::Ordering::Relaxed);
    let prev_submits = PREV_SUBMITS.swap(submits_now, std::sync::atomic::Ordering::Relaxed);
    let draws = drawn.saturating_sub(prev_drawn);
    if dt_us > 36_000 && prev_drawn > 0 && draws >= 200 {
        let count = SLOW_LOGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if count < 5 {
            let tick_us = LAST_TICK_US.load(std::sync::atomic::Ordering::Relaxed);
            tracing::info!(
                "slow frame (LARP_CARD_TIMES): dt={:.2}ms draws={} submits={} last_tick={:.2}ms",
                f64::from(dt_us) / 1000.0,
                draws,
                submits_now.saturating_sub(prev_submits),
                tick_us as f64 / 1000.0,
            );
        }
    }
}

fn push_timing(idx: usize) -> Option<(usize, u64)> {
    let prev = ACTIVE_TIMING.with(|c| c.take()).map(|(p_idx, acc, started)| {
        (p_idx, acc + started.elapsed().as_micros() as u64)
    });
    ACTIVE_TIMING.with(|c| c.set(Some((idx, 0, std::time::Instant::now()))));
    prev
}

fn switch_timing(idx: usize) {
    if let Some((old_idx, acc, started)) = ACTIVE_TIMING.with(|c| c.take()) {
        record_sample(old_idx, acc + started.elapsed().as_micros() as u64);
    }
    ACTIVE_TIMING.with(|c| c.set(Some((idx, 0, std::time::Instant::now()))));
}

fn pop_timing(prev: Option<(usize, u64)>) {
    if let Some((old_idx, acc, started)) = ACTIVE_TIMING.with(|c| c.take()) {
        record_sample(old_idx, acc + started.elapsed().as_micros() as u64);
    }
    if let Some((p_idx, acc)) = prev {
        ACTIVE_TIMING.with(|c| c.set(Some((p_idx, acc, std::time::Instant::now()))));
    }
}

pub(crate) fn report(frames: f64) {
    if !crate::cardzones::times() || frames <= 0.0 {
        return;
    }
    SLOW_LOGS.store(0, std::sync::atomic::Ordering::Relaxed);
    SLOW_RECORD_LOGS.store(0, std::sync::atomic::Ordering::Relaxed);
    let mut parts = Vec::new();
    for i in 0..PLACE_COUNT {
        let us = PLACE_US[i].swap(0, std::sync::atomic::Ordering::Relaxed);
        let calls = PLACE_CALLS[i].swap(0, std::sync::atomic::Ordering::Relaxed);
        let max_us = PLACE_MAX_US[i].swap(0, std::sync::atomic::Ordering::Relaxed);
        if us > 0 || max_us > 0 {
            parts.push((us, format!("{} {:.2}ms ({:.1}/f, max {:.2}ms)", PLACE_NAMES[i], us as f64 / 1000.0 / frames, calls as f64 / frames, max_us as f64 / 1000.0)));
        }
    }
    parts.sort_by(|a, b| b.0.cmp(&a.0));
    let summary: Vec<_> = parts.into_iter().map(|(_, s)| s).collect();
    tracing::info!("submitzones (LARP_CARD_TIMES): {}", summary.join("; "));
    let tick_count = TICK_COUNT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let tick_sum = TICK_SUM_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let tick_max = MAX_TICK_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    if tick_count > 0 {
        tracing::info!(
            "ingame_tick (LARP_CARD_TIMES): avg={:.2}ms max={:.2}ms ({:.1}/f)",
            tick_sum as f64 / 1000.0 / tick_count as f64,
            tick_max as f64 / 1000.0,
            tick_count as f64 / frames,
        );
    }
    let hb_slots = HB_SLOTS.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_spans = HB_SPANS.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_owned = HB_OWNED.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_rebuilds = HB_REBUILDS.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_scan_us = HB_SCAN_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_loop_us = HB_LOOP_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_rebuild_us = HB_REBUILD_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_batch_us = HB_BATCH_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let hb_why = [0, 1, 2, 3, 4].map(|i| HB_WHY[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    if hb_slots > 0 || hb_spans > 0 {
        tracing::info!(
            "heap_buffers detail (LARP_CARD_TIMES): slots={:.1}/f spans={:.1}/f owned={:.1}/f rebuilds={:.2}/f scan={:.2}ms (loop={:.2}ms) rebuild={:.2}ms batch={:.2}ms why=[wr={:.1} rel={:.1} chg={:.1} all={:.1} sw={:.1}]",
            hb_slots as f64 / frames,
            hb_spans as f64 / frames,
            hb_owned as f64 / frames,
            hb_rebuilds as f64 / frames,
            hb_scan_us as f64 / 1000.0 / frames,
            hb_loop_us as f64 / 1000.0 / frames,
            hb_rebuild_us as f64 / 1000.0 / frames,
            hb_batch_us as f64 / 1000.0 / frames,
            hb_why[0], hb_why[1], hb_why[2], hb_why[3], hb_why[4],
        );
        let sb = [0, 1, 2, 3, 4, 5, 6, 7].map(|i| SB_STATS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
        if sb.iter().any(|&v| v > 0.0) {
            tracing::info!(
                "stand detail (LARP_CARD_TIMES): fresh_pers={:.1}/f fresh_trans={:.1}/f fresh_entries={:.1}/f carry_entries={:.1}/f carried={:.1}/f take={:.1}/f const_at={:.1}/f put={:.2}ms",
                sb[0] / frames, sb[1] / frames, sb[2] / frames, sb[3] / frames, sb[4] / frames, sb[5] / frames, sb[6] / frames, sb[7] / (frames * 1000.0),
            );
        }
    }
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    prev_timing: Option<(usize, u64)>,
    timed: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let timed = crate::cardzones::times();
    let prev_timing = if timed { push_timing(place_index(place).0) } else { None };
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, prev_timing, timed };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, prev_timing, timed }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timed = crate::cardzones::times();
    let prev_timing = if timed {
        TOTAL_SUBMITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        push_timing(place_index(Place::Lock).0)
    } else {
        None
    };
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, prev_timing, timed };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, prev_timing, timed }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timed {
            pop_timing(self.prev_timing);
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if crate::cardzones::times() {
        switch_timing(place_index(place).0);
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    if crate::cardzones::times() {
        let started = std::time::Instant::now();
        let r = f();
        record_sample(26, started.elapsed().as_micros() as u64);
        return r;
    }
    f()
}

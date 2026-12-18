//! Cheap diagnostics for a submission that waits long (`LARP_THIN_SLOW_MS`,
//! 30 by default, 0 turns it off). A line says what the title's submitting
//! thread did (inline work, sleeping), how the batch was split (words of the
//! largest list against the total), which thread finished last and how much of
//! its wall time it was on a processor (cycles against wall: far less means it
//! was blocked or not scheduled), which workers were busy or boosted when the
//! submission began, and how long translators waited on a table lock and a
//! rewrite lasted meanwhile. One line every 2 s at most (a wait of 150 ms or
//! more always), with the totals so far, so a run is not flooded.

use super::{Recording, WORKER_SLOTS, trace};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// `LARP_THIN_SLOW_MS` in microseconds (0: off).
pub(super) fn threshold_us() -> u64 {
    static US: OnceLock<u64> = OnceLock::new();
    *US.get_or_init(|| {
        std::env::var("LARP_THIN_SLOW_MS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(1_000)
    })
}

static EPOCH: OnceLock<Instant> = OnceLock::new();
static CYCLES_PER_US: OnceLock<u64> = OnceLock::new();

/// Nanoseconds since the first call, never 0 (0 is "not set").
pub(super) fn ns(t: Instant) -> u64 {
    t.saturating_duration_since(*EPOCH.get_or_init(Instant::now)).as_nanos() as u64 + 1
}

/// Called when the translating threads start: fixes the epoch and measures
/// how many cycles a thread counts in a microsecond (the best of three short
/// spins; a preempted spin only measures less).
pub(super) fn init() {
    EPOCH.get_or_init(Instant::now);
    if threshold_us() == 0 {
        return;
    }
    CYCLES_PER_US.get_or_init(|| {
        let mut best = 0;
        for _ in 0..3 {
            let (Some(c0), t0) = (trace::thread_cycles(), Instant::now()) else { return 0 };
            while t0.elapsed() < Duration::from_micros(700) {
                std::hint::spin_loop();
            }
            let us = t0.elapsed().as_micros() as u64;
            let Some(c1) = trace::thread_cycles() else { return 0 };
            if us != 0 {
                best = best.max(c1.saturating_sub(c0) / us);
            }
        }
        best
    });
}

/// Contended waits of translators on a table's read lock ([`super::reading`]).
pub(super) static READ_WAIT_US: AtomicU64 = AtomicU64::new(0);
pub(super) static READ_WAITS: AtomicU64 = AtomicU64::new(0);
/// Time the title's threads held a global table rewrite ([`super::drain`]).
pub(super) static REWRITE_US: AtomicU64 = AtomicU64::new(0);

/// What one run of a recording by a thread cost, kept on the recording.
/// Made only while a submission is in progress.
pub(super) struct RunTimer<'a> {
    rec: &'a Recording,
    start: Instant,
    cycles: Option<u64>,
    by: u32,
}

impl<'a> RunTimer<'a> {
    pub(super) fn begin(rec: &'a Recording, slot: Option<usize>) -> Option<Self> {
        (threshold_us() != 0 && super::SUBMITTING.load(Relaxed) != 0).then(|| Self {
            rec,
            start: Instant::now(),
            cycles: trace::thread_cycles(),
            by: slot.map_or(u32::MAX, |s| s as u32),
        })
    }
}

impl RunTimer<'_> {
    /// Accounts the run so far (also just before the recording is marked
    /// done, so a submission reading it finds this run) and starts again.
    pub(super) fn flush(&mut self) {
        let end = Instant::now();
        let rec = self.rec;
        rec.ran_ns.fetch_add(end.saturating_duration_since(self.start).as_nanos() as u64, Relaxed);
        let after = trace::thread_cycles();
        if let (Some(before), Some(after)) = (self.cycles, after) {
            rec.cycles.fetch_add(after.saturating_sub(before), Relaxed);
        }
        let _ = rec.first_ns.compare_exchange(0, ns(self.start), Relaxed, Relaxed);
        rec.last_by.store(self.by, Relaxed);
        rec.last_ns.store(ns(end), Relaxed);
        self.start = end;
        self.cycles = after;
    }
}

impl Drop for RunTimer<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// The state when a submission began.
pub(super) struct Snapshot {
    at: Instant,
    busy: u32,
    boosted: u32,
    read_wait_us: u64,
    read_waits: u64,
    rewrite_us: u64,
}

impl Snapshot {
    pub(super) fn take(at: Instant) -> Option<Self> {
        if threshold_us() == 0 {
            return None;
        }
        let (mut busy, mut boosted) = (0u32, 0u32);
        for (i, slot) in WORKER_SLOTS.iter().enumerate().take(32) {
            if slot.epoch.load(Relaxed) & 1 == 1 {
                busy |= 1 << i;
            }
            if slot.is_boosted() {
                boosted |= 1 << i;
            }
        }
        Some(Self {
            at,
            busy,
            boosted,
            read_wait_us: READ_WAIT_US.load(Relaxed),
            read_waits: READ_WAITS.load(Relaxed),
            rewrite_us: REWRITE_US.load(Relaxed),
        })
    }
}

/// What the submitting thread did, as `submitted` counted it.
pub(super) struct Wait {
    pub total_us: u64,
    pub closed_us: u64,
    pub inline_us: u64,
    pub sleep_us: u64,
    pub inline_lists: usize,
    pub waits: usize,
    pub lists: usize,
    pub incomplete: usize,
}

static SLOW_COUNT: AtomicU64 = AtomicU64::new(0);
static SLOW_US: AtomicU64 = AtomicU64::new(0);
static LAST_LOG_NS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

pub(super) fn mask(bits: u32) -> String {
    (0..32).filter(|i| bits >> i & 1 == 1).map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

pub(super) fn report(snap: &Snapshot, wait: &Wait, slots: &[Option<Arc<Recording>>]) {
    let slow = threshold_us();
    if slow == 0 || wait.total_us < slow {
        return;
    }
    let count = SLOW_COUNT.fetch_add(1, Relaxed) + 1;
    let total_us = SLOW_US.fetch_add(wait.total_us, Relaxed) + wait.total_us;
    let now = ns(Instant::now());
    let last = LAST_LOG_NS.load(Relaxed);
    let due = last == 0 || now.saturating_sub(last) >= 2_000_000_000 || wait.total_us >= 150_000;
    if !due {
        SKIPPED.fetch_add(1, Relaxed);
        return;
    }
    LAST_LOG_NS.store(now, Relaxed);
    let submit_ns = ns(snap.at);
    let (mut words_total, mut words_max, mut with_work) = (0u64, 0u64, 0usize);
    let mut finisher: Option<&Arc<Recording>> = None;
    for rec in slots.iter().flatten() {
        let words = rec.handed_words.load(Relaxed);
        words_total += words;
        words_max = words_max.max(words);
        with_work += usize::from(words != 0);
        if rec.last_ns.load(Relaxed) > finisher.map_or(0, |f| f.last_ns.load(Relaxed)) {
            finisher = Some(rec);
        }
    }
    let rate = CYCLES_PER_US.get().copied().unwrap_or(0);
    let (by, lag_us, ran_us, cpu_us, ended_us, last_words) = match finisher {
        Some(f) => {
            let by = f.last_by.load(Relaxed);
            let cycles = f.cycles.load(Relaxed);
            (
                if by == u32::MAX { "inline".to_string() } else { by.to_string() },
                f.first_ns.load(Relaxed) as i64 / 1000 - submit_ns as i64 / 1000,
                f.ran_ns.load(Relaxed) / 1000,
                if rate != 0 { cycles / rate } else { 0 },
                f.last_ns.load(Relaxed).saturating_sub(submit_ns) / 1000,
                f.handed_words.load(Relaxed),
            )
        }
        None => ("none".to_string(), 0, 0, 0, 0, 0),
    };
    let skipped = SKIPPED.swap(0, Relaxed);
    tracing::info!(
        total_us = wait.total_us,
        closed_us = wait.closed_us,
        inline_us = wait.inline_us,
        sleep_us = wait.sleep_us,
        inline_lists = wait.inline_lists,
        waits = wait.waits,
        lists = wait.lists,
        incomplete = wait.incomplete,
        lists_with_work = with_work,
        words_total,
        words_max,
        last_by = %by,
        last_words,
        last_first_after_submit_us = lag_us,
        last_ended_after_submit_us = ended_us,
        last_ran_us = ran_us,
        last_cpu_us = cpu_us,
        busy_workers = %mask(snap.busy),
        boosted_workers = %mask(snap.boosted),
        table_wait_us = READ_WAIT_US.load(Relaxed).saturating_sub(snap.read_wait_us),
        table_waits = READ_WAITS.load(Relaxed).saturating_sub(snap.read_waits),
        rewrite_us = REWRITE_US.load(Relaxed).saturating_sub(snap.rewrite_us),
        slow_so_far = count,
        slow_ms_so_far = total_us / 1000,
        not_logged = skipped,
        "deferred lists: slow submission (LARP_THIN_SLOW_MS; last_by = worker slot that finished last or inline; last_cpu_us far below last_ran_us: that thread was blocked or not scheduled)"
    );
}

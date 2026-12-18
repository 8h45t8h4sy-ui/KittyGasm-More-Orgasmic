//! Job workers woken at the main thread's task-graph joins (`LARP_JOIN_WAKE`,
//! on: `1`; `report` counts only; `all` wakes every worker of a pool; `0`
//! or `off` places nothing).
//!
//! When the title's main thread waits for a task graph
//! (`TaskGraph_WaitAndReset`, +0x5098940) that is not done, work may sit
//! queued in the job pools while their workers sleep: a worker signalled
//! earlier has not been run by Windows yet, and the rest were not asked. The
//! main thread then waits for work no thread is doing. Here, at the join's
//! entry on the main thread, each of the first two pools is read (its
//! workers busy and its queued jobs, from the title's own pool objects) and
//! the title's own `Job_PoolWakeWorkers` (+0x4DA4240) is asked for as many
//! workers as there is work for; what pool 0 cannot take goes to the pool it
//! spills into. Only the main thread acts (learned at its world join, the
//! call at +0x67B774); joins on job workers are left alone.
//!
//! Every place relied on is compared with the image before the hook goes in;
//! on another build nothing is placed. Every 30 s a line gives the joins and
//! the workers woken (`report`: would wake), for an A/B.
//!
//! One hook only, at the function's entry. (A first version also hooked the
//! join's end, inside the function, to time the joins, as the port it
//! follows does; `callhook`'s thunk takes a function's entry stack, so there
//! the stack was 8 bytes off its alignment and the first 30 s line, whose
//! formatting uses aligned SSE stores, faulted: a crash 30 s into play.)
//!
//! Found by GIMZZY (GimzzyLarp V4, `joinwake.rs` and the entry hook in
//! `graphnodes.rs`, GPL-3.0-or-later); re-implemented here after
//! rickestrickster's port in LARP-RR (`crates/larp-hle/src/joinwake.rs`,
//! 92d655de4, where it is off unless `LARP_EXTRA_CPU_OPT=1`): the same sites
//! and pool layout. Its author notes it helps many-core and Intel hosts most
//! and can cost a little on an 8-core X3D part.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off = 0,
    Report = 1,
    Queued = 2,
    All = 3,
}

impl Mode {
    fn parse(v: Option<&str>) -> Option<Mode> {
        Some(match v.map(str::trim) {
            None | Some("" | "1" | "on" | "true") => Mode::Queued,
            Some("0" | "off" | "false") => Mode::Off,
            Some("report") => Mode::Report,
            Some("all") => Mode::All,
            Some(_) => return None,
        })
    }
}

// The places, as image offsets of the retail build.
const WAIT_RESET: usize = 0x509_8940;
const WAIT_RESET_ENTRY: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x20]; // push rsi; sub rsp, 20h
const CREATE_POOL: usize = 0x582_CAB0;
const CREATE_POOL_BYTES: [u8; 21] =
    [0x89, 0xC8, 0x49, 0x89, 0xD0, 0x89, 0xCA, 0x48, 0x8D, 0x0D, 0x42, 0x32, 0x99, 0x01, 0x48, 0xC1, 0xE0, 0x06, 0x48, 0x01, 0xC1];
const POOL_POP: usize = 0x4D9_D9F0;
const POOL_POP_BYTES: [u8; 33] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x63, 0x79, 0x18, 0x48, 0x85, 0xFF, 0x78, 0x44, 0x48, 0x69, 0xDF, 0x08, 0x60,
    0x00, 0x00, 0x48, 0x89, 0xCE, 0x48, 0xFF, 0xC7, 0x48, 0x8B, 0x4E, 0x08,
];
const QUEUE_EMPTY: usize = 0x4D9_DA50;
const QUEUE_EMPTY_BYTES: [u8; 11] = [0x8B, 0x01, 0x8B, 0x49, 0x04, 0x39, 0xC8, 0x0F, 0x94, 0xC0, 0xC3];
const QUEUE_POP: usize = 0x4D9_DA60;
const QUEUE_POP_BYTES: [u8; 15] = [0x8B, 0x41, 0x04, 0x41, 0x89, 0xC0, 0x89, 0xC2, 0x41, 0x81, 0xE0, 0xFF, 0x07, 0x00, 0x00];
const SIGNAL_PENDING: usize = 0x4DA_4200;
const SIGNAL_BYTES: [u8; 60] = [
    0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x89, 0xD6, 0x48, 0x89, 0xCF, 0x83, 0xC6, 0x0F, 0xC1, 0xEE, 0x04, 0x89, 0xF2, 0xE8,
    0x28, 0x00, 0x00, 0x00, 0x2B, 0x77, 0x14, 0x85, 0xF6, 0x7E, 0x09, 0x48, 0x8B, 0x4F, 0x28, 0x48, 0x85, 0xC9, 0x75, 0x07,
    0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3, 0x89, 0xF2, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xE9, 0x04, 0x00, 0x00, 0x00,
];
/// `Job_PoolWakeWorkers(pool, wanted)`.
const WAKE_WORKERS: usize = 0x4DA_4240;
const WAKE_BYTES: [u8; 150] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x71, 0x14, 0x48, 0x85, 0xF6, 0x74, 0x79, 0x48, 0x8B,
    0x01, 0x39, 0xF2, 0x49, 0x89, 0xF0, 0x0F, 0x4D, 0xD6, 0x49, 0xC1, 0xE0, 0x06, 0x45, 0x31, 0xC9, 0x66, 0x66, 0x66, 0x2E,
    0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x8B, 0x54, 0x08, 0x10, 0x49, 0x83, 0xC1, 0x40, 0x44, 0x29, 0xD2,
    0x4D, 0x39, 0xC8, 0x75, 0xEF, 0x85, 0xD2, 0x7E, 0x46, 0xBF, 0x01, 0x00, 0x00, 0x00, 0xBB, 0x10, 0x00, 0x00, 0x00, 0x48,
    0x8B, 0x01, 0x44, 0x8B, 0x04, 0x18, 0x45, 0x85, 0xC0, 0x75, 0x20, 0xC7, 0x04, 0x18, 0x01, 0x00, 0x00, 0x00, 0xFF, 0xCA,
    0x49, 0x89, 0xCE, 0x48, 0x8B, 0x44, 0x18, 0x08, 0x89, 0xD5, 0x48, 0x89, 0xC1, 0xE8, 0x7A, 0x16, 0x26, 0xFB, 0x4C, 0x89,
    0xF1, 0x89, 0xEA, 0x48, 0x39, 0xF7, 0x73, 0x0B, 0x48, 0xFF, 0xC7, 0x48, 0x83, 0xC3, 0x40, 0x85, 0xD2, 0x7F, 0xC4, 0x48,
    0x83, 0xC4, 0x20, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5E, 0xC3,
];
/// The four pool objects, 0x40 bytes each: +0 workers (0x40 each, +0x10
/// busy), +8 queues (0x6008 each: push and pop cursors), +0x10 index, +0x14
/// workers, +0x18 the last priority level, +0x28 the pool it spills into.
const POOLS: usize = 0x71B_FD00;
const POOL_SIZE: usize = 0x40;
/// The world join's return address: the main thread's join.
const MAIN_JOIN_RET: u64 = 0x67_B779;

static MODE: AtomicU32 = AtomicU32::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
/// Each pool read whole once: one that later reads wrong is counted.
static SEEN: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Joins on the main thread, those with work queued and a worker free,
/// workers asked for (in pools 0 and 1, and spilled; under `report`, would
/// be), pools that read wrong.
struct Counts {
    joins: AtomicU64,
    could_help: AtomicU64,
    woken: AtomicU64,
    spilled: AtomicU64,
    would_wake: AtomicU64,
    bad: AtomicU64,
}
static C: Counts = Counts {
    joins: AtomicU64::new(0),
    could_help: AtomicU64::new(0),
    woken: AtomicU64::new(0),
    spilled: AtomicU64::new(0),
    would_wake: AtomicU64::new(0),
    bad: AtomicU64::new(0),
};
static START: OnceLock<Instant> = OnceLock::new();
static NEXT_LINE: AtomicU64 = AtomicU64::new(30);

fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::Report,
        2 => Mode::Queued,
        3 => Mode::All,
        _ => Mode::Off,
    }
}

fn now_s() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_secs()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Pool {
    workers: u32,
    busy: u32,
    queued: u32,
}

impl Pool {
    /// Workers to ask the title for: enough for the queued work (`all`:
    /// every worker), and how many of them are not busy now.
    fn ask(self, m: Mode) -> (u32, u32) {
        let ask = if m == Mode::All { self.workers } else { (self.busy + self.queued).min(self.workers) };
        (ask, ask.saturating_sub(self.busy))
    }
    /// Work beyond the pool's workers, for the pool it spills into.
    fn excess(self) -> u32 {
        (self.busy + self.queued).saturating_sub(self.workers)
    }
}

/// Jobs queued over a pool's levels from their (push, pop) cursors; a
/// queue whose cursors do not make sense (more than its 2,048 slots) adds
/// nothing.
fn queued(cursors: &[(u32, u32)]) -> u32 {
    cursors.iter().map(|&(push, pop)| push.wrapping_sub(pop)).filter(|&d| d <= 2048).sum()
}

fn pool_at(i: usize) -> usize {
    BASE.load(Relaxed) + POOLS + i * POOL_SIZE
}

/// Pool `i` as the title holds it now; `None` if it is not made or does
/// not read as a pool.
fn pool(i: usize) -> Option<Pool> {
    if i > 3 || BASE.load(Relaxed) == 0 {
        return None;
    }
    let p = pool_at(i);
    // SAFETY: the pool objects lie in the image's data (their code compared
    // at install); their arrays are made at the process's start and kept.
    unsafe {
        let workers = (p as *const usize).read_volatile();
        let queues = ((p + 8) as *const usize).read_volatile();
        let index = ((p + 0x10) as *const u32).read_volatile();
        let n = ((p + 0x14) as *const u32).read_volatile();
        let levels = ((p + 0x18) as *const i32).read_volatile();
        if workers == 0 || queues == 0 || index as usize != i || !(1..=64).contains(&n) || !(0..16).contains(&levels) {
            return None;
        }
        let busy = (0..n as usize).map(|k| ((workers + k * 0x40 + 0x10) as *const u32).read_volatile().min(1)).sum();
        let mut cursors = [(0u32, 0u32); 16];
        for (l, c) in cursors.iter_mut().enumerate().take(levels as usize + 1) {
            let q = queues + l * 0x6008;
            *c = ((q as *const u32).read_volatile(), ((q + 4) as *const u32).read_volatile());
        }
        Some(Pool { workers: n, busy, queued: queued(&cursors[..levels as usize + 1]) })
    }
}

/// The wakes for one join: `(pool address, workers asked for)`, none where
/// the address is 0.
fn plan(m: Mode) -> [(usize, u32); 3] {
    let mut out = [(0usize, 0u32); 3];
    let pools = [pool(0), pool(1)];
    for (i, p) in pools.iter().enumerate() {
        if p.is_some() {
            SEEN[i].store(true, Relaxed);
        } else if SEEN[i].load(Relaxed) {
            C.bad.fetch_add(1, Relaxed);
        }
    }
    if pools.iter().flatten().any(|p| p.queued > 0 && p.busy < p.workers) {
        C.could_help.fetch_add(1, Relaxed);
    }
    for (i, p) in pools.iter().enumerate() {
        let Some(p) = *p else { continue };
        let (ask, wake) = p.ask(m);
        if m == Mode::Report {
            C.would_wake.fetch_add(u64::from(p.ask(Mode::Queued).1), Relaxed);
        } else if wake > 0 {
            out[i] = (pool_at(i), ask);
            C.woken.fetch_add(u64::from(wake), Relaxed);
        }
    }
    // What pool 0 has beyond its workers goes to the pool it spills into.
    if m == Mode::Queued
        && let Some(p) = pools[0]
        && p.excess() > 0
    {
        // SAFETY: pool 0 read as a pool above.
        let link = unsafe { ((pool_at(0) + 0x28) as *const usize).read_volatile() };
        match (1..4).find(|&k| pool_at(k) == link) {
            Some(k) => match pool(k) {
                Some(q) => {
                    let ask = (q.busy + p.excess()).min(q.workers);
                    let wake = ask.saturating_sub(q.busy);
                    if wake > 0 {
                        if k == 1 && out[1].0 != 0 {
                            out[1].1 = out[1].1.max(ask);
                        } else {
                            out[2] = (link, ask);
                        }
                        C.spilled.fetch_add(u64::from(wake), Relaxed);
                    }
                }
                None => {
                    C.bad.fetch_add(1, Relaxed);
                }
            },
            None if link == 0 => {}
            None => {
                C.bad.fetch_add(1, Relaxed);
            }
        }
    }
    out
}

/// At `TaskGraph_WaitAndReset`'s entry (`rcx` the graph).
unsafe extern "C" fn join_entered(regs: *mut Regs) {
    let m = mode();
    if m == Mode::Off {
        return;
    }
    // SAFETY: the loader's saved registers.
    let (graph, ret) = unsafe { ((*regs).rcx, (*regs).ret) };
    if graph == 0 {
        return;
    }
    // SAFETY: GetCurrentThreadId has no preconditions.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    match MAIN_TID.load(Relaxed) {
        0 if ret.wrapping_sub(BASE.load(Relaxed) as u64) == MAIN_JOIN_RET => MAIN_TID.store(tid, Relaxed),
        0 => return,
        main if main != tid => return,
        _ => {}
    }
    // SAFETY: the title's task graph: its count of nodes left at +0x48 and
    // its nodes at +0xb0.
    let (left, nodes) =
        unsafe { (((graph + 0x48) as *const u32).read_unaligned(), ((graph + 0xb0) as *const u32).read_unaligned()) };
    if left == 0 || nodes == 0 {
        return;
    }
    C.joins.fetch_add(1, Relaxed);
    let wakes = std::panic::catch_unwind(|| plan(m)).unwrap_or_default();
    if m != Mode::Report {
        // SAFETY: `Job_PoolWakeWorkers`, compared at install; pools read as
        // pools in `plan`.
        let wake: unsafe extern "C" fn(u64, u32) =
            unsafe { std::mem::transmute::<usize, _>(BASE.load(Relaxed) + WAKE_WORKERS) };
        for &(at, ask) in wakes.iter().filter(|w| w.0 != 0) {
            // SAFETY: as above, on the title's main thread inside its join.
            unsafe { wake(at as u64, ask) };
        }
    }
    say();
}

/// The counts, every 30 s.
fn say() {
    let next = NEXT_LINE.load(Relaxed);
    let secs = now_s();
    if secs < next || NEXT_LINE.compare_exchange(next, secs + 30, Relaxed, Relaxed).is_err() {
        return;
    }
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    tracing::info!(
        joins = take(&C.joins),
        could_help = take(&C.could_help),
        woken = take(&C.woken),
        spilled = take(&C.spilled),
        would_wake = take(&C.would_wake),
        pools_read_wrong = C.bad.load(Relaxed),
        "join wake, last 30 s: the main thread's task-graph joins, those with work queued and a worker free, workers \
         woken (and spilled to the next pool; would_wake under report)"
    );
}

/// The places whose bytes differ from the image's, named.
///
/// # Safety
/// `base` is the mapped image, which holds every place listed.
unsafe fn differing(base: usize) -> Vec<&'static str> {
    let checks: [(&'static str, usize, &[u8]); 7] = [
        ("TaskGraph_WaitAndReset", WAIT_RESET, &WAIT_RESET_ENTRY),
        ("Job_CreatePoolN", CREATE_POOL, &CREATE_POOL_BYTES),
        ("Job_PoolPop", POOL_POP, &POOL_POP_BYTES),
        ("the queue-empty test", QUEUE_EMPTY, &QUEUE_EMPTY_BYTES),
        ("Job_QueuePop", QUEUE_POP, &QUEUE_POP_BYTES),
        ("Job_PoolSignalPending", SIGNAL_PENDING, &SIGNAL_BYTES),
        ("Job_PoolWakeWorkers", WAKE_WORKERS, &WAKE_BYTES),
    ];
    checks
        .into_iter()
        // SAFETY: inside the mapped image.
        .filter(|&(_, at, want)| unsafe { std::slice::from_raw_parts((base + at) as *const u8, want.len()) } != want)
        .map(|c| c.0)
        .collect()
}

/// Places the join wake on the retail build. Call before the title runs.
///
/// # Safety
/// `base` is the mapped image of the build `blake3_hex` names, and no title
/// code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    let asked = std::env::var("LARP_JOIN_WAKE").ok();
    let Some(m) = Mode::parse(asked.as_deref()) else {
        tracing::warn!("join wake: LARP_JOIN_WAKE={} is not 0, report, 1 or all; nothing placed", asked.unwrap_or_default());
        return;
    };
    if m == Mode::Off {
        tracing::info!("join wake: off (LARP_JOIN_WAKE=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL) || size < POOLS + 4 * POOL_SIZE {
        tracing::info!("join wake: not for this build; nothing placed");
        return;
    }
    // SAFETY: the caller's mapped image, which holds every place (size above).
    let differ = unsafe { differing(base) };
    if !differ.is_empty() {
        tracing::warn!(differ = %differ.join(", "), "join wake: the title's code is not as expected; nothing placed");
        return;
    }
    BASE.store(base, Relaxed);
    START.get_or_init(Instant::now);
    // SAFETY: the bytes compared above, the function's entry; no title
    // thread runs yet.
    if let Err(e) = unsafe { callhook::hook_entry(base + WAIT_RESET, &WAIT_RESET_ENTRY, join_entered) } {
        tracing::warn!("join wake: TaskGraph_WaitAndReset not hooked ({e}); nothing placed");
        return;
    }
    MODE.store(m as u32, Relaxed);
    tracing::info!(
        mode = ?m,
        "join wake: on (LARP_JOIN_WAKE; 0 turns it off, report counts only): at the main thread's task-graph joins, \
         sleeping job workers are woken for the work queued in their pools"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_its_values() {
        assert_eq!(Mode::parse(None), Some(Mode::Queued));
        assert_eq!(Mode::parse(Some(" 1 ")), Some(Mode::Queued));
        assert_eq!(Mode::parse(Some("off")), Some(Mode::Off));
        assert_eq!(Mode::parse(Some("0")), Some(Mode::Off));
        assert_eq!(Mode::parse(Some("report")), Some(Mode::Report));
        assert_eq!(Mode::parse(Some("all")), Some(Mode::All));
        assert_eq!(Mode::parse(Some("maybe")), None);
    }

    #[test]
    fn workers_are_asked_for_the_work_there_is() {
        let p = Pool { workers: 8, busy: 3, queued: 2 };
        assert_eq!(p.ask(Mode::Queued), (5, 2));
        assert_eq!(p.ask(Mode::All), (8, 5));
        assert_eq!(p.excess(), 0);
        let full = Pool { workers: 8, busy: 6, queued: 7 };
        assert_eq!(full.ask(Mode::Queued), (8, 2));
        assert_eq!(full.excess(), 5);
        assert_eq!(Pool { workers: 4, busy: 4, queued: 0 }.ask(Mode::Queued), (4, 0));
    }

    #[test]
    fn queues_that_do_not_make_sense_add_nothing() {
        assert_eq!(queued(&[(10, 7), (5, 5)]), 3);
        assert_eq!(queued(&[(2, u32::MAX - 1)]), 4);
        assert_eq!(queued(&[(7, 10), (3, 1)]), 2);
        assert_eq!(queued(&[(5000, 0)]), 0);
    }
}

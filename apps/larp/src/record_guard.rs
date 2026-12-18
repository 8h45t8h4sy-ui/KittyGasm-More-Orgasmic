//! The title's record sets kept from passing their 16-bit capacity (on by
//! default; `LARP_RECORD_GUARD=0` leaves the title's code as it is).
//!
//! A set grows with a capacity computed in 32 bits and stored in 16
//! (`larp_game::hooks::RecordSetGuard` has the sites), so a set whose
//! records pass 0xFFE0 bytes gets a capacity of a few bytes and the next
//! pushes write about 64 KiB below its buffer: memory corrupted, a crash
//! some time later, in long sessions. Type-0x1a records are the one kind the
//! title's compaction never drops, so a set of them holds every one pushed
//! since it was last cleared.
//!
//! The pusher of those records has no way to refuse a push, so the guard
//! sits at its entry: when the push would take the set's used bytes past
//! [`NEAR`] and its live records are that many too, the oldest live records
//! are killed with the title's own kill (as its dedup kills the records it
//! drops) until at most [`KEEP`] live bytes are left, the title's own
//! compaction runs on the set, and the push goes on into a consistent set of
//! about 680 records. A set whose records do not add up is left alone. On
//! every other push the cost is a thread-local flag and one 16-bit load.
//!
//! Found and first fixed by GIMZZY (GimzzyLarp V4, `crates/larp-hle/src/
//! recguard.rs`, `LARP_RECSET_GUARD`, GPL-3.0-or-later; 0.05 ms a frame over
//! a 2,000 s run, measured there). Re-implemented here after the two ports of
//! it: upstream's `zeref/fix-recset-16bit-overflow-guard` (714178537,
//! ZerefDragnee1l: the byte checks of every site before the hook) and
//! darner's `DARNER_RECORD_GUARD` (`e41113d2c`, Lucid: on by default, the
//! count in a line at most every 30 s). Same entry hook, test and remedy.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// A push is near the limit when it would take the set's used bytes past
/// this.
const NEAR: u32 = 0xFF00;
/// The oldest live records are killed down to this many live bytes.
const KEEP: u32 = 0x8000;
/// A type-0x1a record's size, which each push adds.
const PUSH: u32 = 0x30;
/// The least time between two lines of the counts.
const LINE_EVERY: u64 = 30;
/// Lines about a set whose records did not add up.
const BROKEN_LINES: usize = 16;

/// The title's kill (`record`) and compaction (`set`), set before the hook
/// goes in.
static KILL: AtomicUsize = AtomicUsize::new(0);
static COMPACT: AtomicUsize = AtomicUsize::new(0);
/// Overflows prevented, records killed for them, sets near the limit whose
/// records did not add up (left alone), and sets that after the remedy did
/// not add up or were still near (should stay 0).
static PREVENTED: AtomicU64 = AtomicU64::new(0);
static KILLED: AtomicU64 = AtomicU64::new(0);
static BROKEN: AtomicU64 = AtomicU64::new(0);
static AFTER_BAD: AtomicU64 = AtomicU64::new(0);
/// Seconds since `START` (plus 1) of the last line; 0 for none yet.
static LAST_LINE: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();
static BROKEN_TOLD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Inside the remedy: a push it causes is not looked at again.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

type TitleFn = unsafe extern "system" fn(u64);

/// A set's header, as far as the guard reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Head {
    base: u64,
    count: u16,
    used: u16,
    cap: u16,
    flags: u16,
}

impl Head {
    /// From the set's first 0x30 bytes.
    fn from(b: &[u8; 0x30]) -> Head {
        let word = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        Head {
            base: u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
            count: word(0x24),
            used: word(0x26),
            cap: word(0x28),
            flags: word(0x2a),
        }
    }
}

/// A record: where, its size, its type (0: dead).
type Record = (u64, u8, u8);

/// The set's records, newest first (the records lie from `base + cap -
/// used` to `base + cap`, each giving its size and type in its bytes 0xe
/// and 0xf), read with `read` (16 bytes at an address); `None` where the
/// header or the records do not add up. Reads only inside the buffer.
fn records(h: &Head, read: impl Fn(u64) -> [u8; 16]) -> Option<Vec<Record>> {
    if h.cap == 0
        || h.used > h.cap
        || h.base < 1 << 16
        || h.base >= 1 << 47
        || u32::from(h.count) * 0x10 > u32::from(h.used)
    {
        return None;
    }
    let end = h.base + u64::from(h.cap);
    let mut at = end - u64::from(h.used);
    let mut out = Vec::with_capacity(usize::from(h.count));
    for _ in 0..h.count {
        if at + 0x10 > end {
            return None;
        }
        let r = read(at);
        let (size, kind) = (r[0xe], r[0xf]);
        if size < 0x10 || kind > 0x24 || at + u64::from(size) > end {
            return None;
        }
        out.push((at, size, kind));
        at += u64::from(size);
    }
    (at == end).then_some(out)
}

fn live(recs: &[Record]) -> u32 {
    recs.iter().filter(|r| r.2 != 0).map(|r| u32::from(r.1)).sum()
}

/// The oldest live records to kill so that at most `keep` live bytes are
/// left, oldest first; and the live bytes left.
fn oldest_to_kill(recs: &[Record], keep: u32) -> (Vec<u64>, u32) {
    let mut left = live(recs);
    let mut kill = Vec::new();
    for &(at, size, kind) in recs.iter().rev() {
        if left <= keep {
            break;
        }
        if kind != 0 {
            kill.push(at);
            left -= u32::from(size);
        }
    }
    (kill, left)
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The records do not add up: left alone.
    Broken,
    /// Enough of the used bytes are dead records: the title's own
    /// compaction (on the grow) makes the room.
    Room,
    Kill(Vec<u64>),
}

fn plan(h: &Head, read: impl Fn(u64) -> [u8; 16]) -> Plan {
    let Some(recs) = records(h, read) else {
        return Plan::Broken;
    };
    if live(&recs) + PUSH <= NEAR {
        return Plan::Room;
    }
    Plan::Kill(oldest_to_kill(&recs, KEEP).0)
}

/// The places of `checks` whose bytes differ from the image's (or lie
/// outside it), described.
///
/// # Safety
/// `base..base + size` is the mapped image, readable.
unsafe fn differing(base: usize, size: usize, checks: &[(usize, &[u8], &str)]) -> Vec<String> {
    let mut out = Vec::new();
    for &(rva, want, what) in checks {
        if rva.checked_add(want.len()).is_none_or(|end| end > size) {
            out.push(format!("{rva:#x} ({what}): outside the image"));
            continue;
        }
        // SAFETY: inside the image, by the test above.
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) };
        if got != want {
            out.push(format!("{rva:#x} ({what}): {got:02x?}, not {want:02x?}"));
        }
    }
    out
}

/// A line of the counts, at the first prevention and then at most every
/// [`LINE_EVERY`] s.
fn say() {
    let now = START.get_or_init(Instant::now).elapsed().as_secs() + 1;
    let last = LAST_LINE.load(Relaxed);
    if (last != 0 && now < last + LINE_EVERY) || LAST_LINE.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    tracing::warn!(
        prevented = PREVENTED.load(Relaxed),
        records_killed = KILLED.load(Relaxed),
        sets_left_alone = BROKEN.load(Relaxed),
        bad_after = AFTER_BAD.load(Relaxed),
        "record guard: record sets kept from passing their 16-bit capacity (each would have corrupted memory); \
         bad_after should stay 0"
    );
}

/// The remedy, on the pushing thread, for the set `c` near the limit.
///
/// # Safety
/// `c` is the set the title is pushing into on this thread.
#[cold]
#[inline(never)]
unsafe fn remedy(c: u64) {
    // SAFETY: the set's header, on the thread that pushes into it.
    let read_head = || Head::from(&unsafe { std::ptr::read_volatile(c as *const [u8; 0x30]) });
    // SAFETY: `records` reads only inside the set's buffer.
    let read = |at: u64| unsafe { std::ptr::read_volatile(at as *const [u8; 16]) };
    let before = read_head();
    if u32::from(before.used) + PUSH <= NEAR {
        return;
    }
    let kill = match plan(&before, read) {
        Plan::Room => return,
        Plan::Broken => {
            BROKEN.fetch_add(1, Relaxed);
            if BROKEN_TOLD.fetch_add(1, Relaxed) < BROKEN_LINES {
                tracing::warn!(
                    set = format_args!("{c:#x}"),
                    count = before.count,
                    used = format_args!("{:#x}", before.used),
                    cap = format_args!("{:#x}", before.cap),
                    flags = format_args!("{:#x}", before.flags),
                    "record guard: a set near its 16-bit capacity whose records do not add up: left alone"
                );
            }
            return;
        }
        Plan::Kill(kill) if kill.is_empty() => return,
        Plan::Kill(kill) => kill,
    };
    let (kill_at, compact_at) = (KILL.load(Relaxed), COMPACT.load(Relaxed));
    if kill_at == 0 || compact_at == 0 {
        return;
    }
    // SAFETY: the title's own functions, whose bytes were compared before
    // the hook went in.
    let (kill_fn, compact_fn) =
        unsafe { (std::mem::transmute::<usize, TitleFn>(kill_at), std::mem::transmute::<usize, TitleFn>(compact_at)) };
    struct Busy;
    impl Drop for Busy {
        fn drop(&mut self) {
            let _ = BUSY.try_with(|b| b.set(false));
        }
    }
    let _ = BUSY.try_with(|b| b.set(true));
    let busy = Busy;
    for &at in &kill {
        // SAFETY: a live record of this set, found by `records`.
        unsafe { kill_fn(at) };
    }
    // SAFETY: the set being pushed into on this thread.
    unsafe { compact_fn(c) };
    drop(busy);
    let after = read_head();
    let ok = records(&after, read).is_some() && u32::from(after.used) + PUSH <= NEAR;
    PREVENTED.fetch_add(1, Relaxed);
    KILLED.fetch_add(kill.len() as u64, Relaxed);
    if !ok {
        AFTER_BAD.fetch_add(1, Relaxed);
        tracing::error!(
            set = format_args!("{c:#x}"),
            killed = kill.len(),
            before_used = format_args!("{:#x}", before.used),
            after_count = after.count,
            after_used = format_args!("{:#x}", after.used),
            after_cap = format_args!("{:#x}", after.cap),
            "record guard: after the remedy the set does not add up or is still near its capacity"
        );
    }
    say();
}

/// At the type-0x1a pusher's entry (`rcx` the set).
unsafe extern "C" fn at_push(regs: *mut larp_loader::callhook::Regs) {
    if BUSY.try_with(Cell::get).unwrap_or(true) {
        return;
    }
    // SAFETY: the loader passes the saved registers.
    let c = unsafe { (*regs).rcx };
    if c == 0 || c & 7 != 0 || c >= 1 << 47 {
        return;
    }
    // SAFETY: an aligned user-mode set, its bytes used at +0x26.
    let used = unsafe { ((c + 0x26) as *const u16).read_volatile() };
    if u32::from(used) + PUSH <= NEAR {
        return;
    }
    // SAFETY: the set the title is pushing into on this thread.
    unsafe { remedy(c) };
}

/// `LARP_RECORD_GUARD=0` (or `off`) turns the guard off.
fn asked_off() -> bool {
    std::env::var("LARP_RECORD_GUARD").is_ok_and(|v| matches!(v.trim(), "0" | "off"))
}

/// Places the guard for a known build after comparing every place it
/// relies on with the image at `base` (`size` bytes). Call before the
/// title runs.
pub fn install(blake3_hex: &str, base: usize, size: usize) {
    const WITHOUT: &str = "long sessions may corrupt memory when a record set passes its 16-bit capacity";
    if asked_off() {
        tracing::warn!("record guard: off (LARP_RECORD_GUARD=0): {WITHOUT}");
        return;
    }
    let Some(r) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.record_set_guard.as_ref()) else {
        tracing::warn!("record guard: none for this build: {WITHOUT}");
        return;
    };
    // SAFETY: the mapped image of `size` bytes.
    let differ = unsafe { differing(base, size, r.checks) };
    if !differ.is_empty() {
        tracing::warn!(differ = %differ.join("; "), "record guard: the title's code is not as expected; nothing placed: {WITHOUT}");
        return;
    }
    KILL.store(base + r.kill, Relaxed);
    COMPACT.store(base + r.compact, Relaxed);
    START.get_or_init(Instant::now);
    let f = &r.pusher;
    // SAFETY: the image whose bytes were compared above; the entry is whole
    // position-independent instructions; no title thread runs yet.
    match unsafe { larp_loader::callhook::hook_entry(base + f.rva, f.entry, at_push) } {
        Ok(()) => tracing::info!(
            "record guard: on (LARP_RECORD_GUARD=0 turns it off), at the type-0x1a pusher title+{:#x}, {} places \
             compared: a push past {NEAR:#x} live bytes drops the set's oldest records to {KEEP:#x} and compacts it",
            f.rva,
            r.checks.len()
        ),
        Err(e) => tracing::warn!("record guard: not placed at title+{:#x}: {e}; {WITHOUT}", f.rva),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
    const BASE: u64 = 0x10_0000;

    /// A set of `cap` bytes holding records of `(size, type)`, newest first.
    fn set(specs: &[(u8, u8)], cap: u16) -> (Vec<u8>, Head) {
        let mut buf = vec![0u8; usize::from(cap)];
        let used: usize = specs.iter().map(|s| usize::from(s.0)).sum();
        let mut at = usize::from(cap) - used;
        for &(size, kind) in specs {
            buf[at + 0xe] = size;
            buf[at + 0xf] = kind;
            at += usize::from(size);
        }
        (buf, Head { base: BASE, count: specs.len() as u16, used: used as u16, cap, flags: 0x5000 })
    }

    fn reader(buf: &[u8]) -> impl Fn(u64) -> [u8; 16] + '_ {
        move |at| {
            let i = (at - BASE) as usize;
            buf[i..i + 16].try_into().unwrap()
        }
    }

    #[test]
    fn the_build_has_its_table() {
        let r = larp_game::hooks::hooks(RETAIL).and_then(|h| h.record_set_guard).expect("the build's entry");
        assert_eq!(r.pusher.entry.len(), 9);
        assert!(r.pusher.rip_relative.is_empty());
        assert_eq!(r.checks[0].0, r.pusher.rva);
        assert!(r.checks[0].1.starts_with(r.pusher.entry));
        assert!(r.checks.iter().any(|c| c.0 == r.kill));
        assert!(r.checks.iter().any(|c| c.0 == r.compact));
    }

    #[test]
    fn the_header_is_read_at_its_offsets() {
        let mut b = [0u8; 0x30];
        b[8..16].copy_from_slice(&0x1234_5678_9abcu64.to_le_bytes());
        b[0x24..0x26].copy_from_slice(&0x554u16.to_le_bytes());
        b[0x26..0x28].copy_from_slice(&0xffd0u16.to_le_bytes());
        b[0x28..0x2a].copy_from_slice(&0xffe0u16.to_le_bytes());
        b[0x2a..0x2c].copy_from_slice(&0x5000u16.to_le_bytes());
        assert_eq!(Head::from(&b), Head { base: 0x1234_5678_9abc, count: 0x554, used: 0xffd0, cap: 0xffe0, flags: 0x5000 });
    }

    /// 1,364 live records at the brink: the oldest go, down to 0x8000 live
    /// bytes, the newest stay.
    #[test]
    fn at_the_brink_the_oldest_live_records_go() {
        let (buf, h) = set(&vec![(0x30, 0x1a); 1364], 0xffe0);
        let recs = records(&h, reader(&buf)).unwrap();
        let Plan::Kill(kill) = plan(&h, reader(&buf)) else { panic!("a set at the brink is trimmed") };
        let left = u32::from(h.used) - kill.len() as u32 * PUSH;
        assert!(left <= KEEP && left + PUSH > KEEP);
        assert_eq!(kill[0], recs.last().unwrap().0);
        assert!(kill.windows(2).all(|w| w[0] > w[1]));
        assert!(!kill.contains(&recs[0].0));
    }

    /// Dead records are room enough, and never killed.
    #[test]
    fn dead_records_are_room_and_are_not_killed() {
        let mut specs = vec![(0x30, 0); 100];
        specs.extend(std::iter::repeat_n((0x30, 0x1a), 1264));
        let (buf, h) = set(&specs, 0xffe0);
        assert_eq!(plan(&h, reader(&buf)), Plan::Room);

        let mut specs = vec![(0x30, 0x1a); 1362];
        specs.extend([(0x30, 0), (0x30, 0)]);
        let (buf, h) = set(&specs, 0xffe0);
        let recs = records(&h, reader(&buf)).unwrap();
        let (kill, left) = oldest_to_kill(&recs, KEEP);
        assert!(left <= KEEP);
        assert!(!kill.contains(&recs[1363].0) && !kill.contains(&recs[1362].0));
        assert_eq!(kill[0], recs[1361].0);
    }

    #[test]
    fn sets_that_do_not_add_up_are_left_alone() {
        let (buf, h) = set(&vec![(0x30, 0x1a); 10], 0x200);
        assert!(records(&h, reader(&buf)).is_some());
        for bad in [
            Head { cap: 0, ..h },
            Head { used: h.cap + 1, ..h },
            Head { base: 0x1000, ..h },
            Head { base: 1 << 47, ..h },
            Head { count: 0x30, ..h },
            Head { count: 9, ..h },
        ] {
            assert!(records(&bad, reader(&buf)).is_none(), "{bad:?}");
        }
        let first = usize::from(h.cap) - usize::from(h.used);
        for (at, value) in [(first + 0x30 + 0xe, 0x08), (first + 0x30 + 0xf, 0x25), (first + 9 * 0x30 + 0xe, 0x40)] {
            let mut b = buf.clone();
            b[at] = value;
            assert!(records(&h, reader(&b)).is_none());
            assert_eq!(plan(&h, reader(&b)), Plan::Broken);
        }
    }

    #[test]
    fn the_bytes_are_compared_and_bounded() {
        let image = [0x41u8, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];
        let base = image.as_ptr() as usize;
        // SAFETY: the slice above.
        let same = unsafe { differing(base, image.len(), &[(0, &image[..4], "head"), (4, &image[4..], "tail")]) };
        assert!(same.is_empty(), "{same:?}");
        // SAFETY: as above; the out-of-bounds entry is refused before reading.
        let differ = unsafe { differing(base, image.len(), &[(1, &[0x00], "changed"), (8, &[0x28, 0x00], "past the end")]) };
        assert_eq!(differ.len(), 2, "{differ:?}");
    }
}

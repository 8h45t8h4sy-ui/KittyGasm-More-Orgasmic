//! `LARP_MAIN_CORE=1`: the title's main thread on a core of its own (as
//! KittyGasm's `CORE_THREADS=main`), off by default.
//!
//! One core of those the title's threads run on (the placement's better
//! cores, or all of the process's where its cores are alike) is the main
//! thread's: both of its hardware threads, chosen as the highest-numbered
//! such core. It takes it only on a CPU with six or more such cores and two
//! hardware threads a core, where one core is a sixth or less of them.
//!
//! Everything else is kept off that core with Windows CPU sets, which the
//! scheduler intersects with a thread's affinity mask (the placement's binds
//! stay as they are):
//! - At start, the process's default CPU sets become every set but the
//!   core's: every thread with no CPU sets of its own, ours, the title's, the
//!   card driver's, the D3D12 runtime's and the thread pool's, now and as each
//!   starts, keeps off it with nothing to poll.
//! - The main thread selects the core's sets for itself.
//! - A watcher, every [`WATCH_EVERY`], takes the core out of any other
//!   thread's own CPU sets (a library may select some; KittyGasm's watcher placed
//!   every thread this way, this one only those).
//!
//! Unlike KittyGasm: any GPU (KittyGasm: AMD only); within the placement's better
//! cores (on a CPU with a larger-cache CCD, a core of that one); no `busiest`
//! mode. Where the host lacks CPU sets (older Windows, Wine) nothing is done.

use std::ffi::c_void;
use std::sync::OnceLock;

/// How often the watcher looks.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `value` (of `LARP_MAIN_CORE`) asks for it.
fn wanted_for(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// `LARP_MAIN_CORE`, read once.
pub(super) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| wanted_for(std::env::var("LARP_MAIN_CORE").ok().as_deref()))
}

/// One CPU set, as `GetSystemCpuSetInformation` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Set {
    id: u32,
    group: u16,
    /// Its processor's number in its group.
    logical: u8,
    core: u8,
    class: u8,
}

/// The sets in `bytes` (`SYSTEM_CPU_SET_INFORMATION` records: size at 0, type
/// at 4, id at 8, group at 12, logical processor at 14, core at 15,
/// efficiency class at 18).
fn parse(bytes: &[u8]) -> Vec<Set> {
    let mut sets = Vec::new();
    let mut at = 0;
    while at + 20 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        if size < 20 || at + size > bytes.len() {
            break;
        }
        let r = &bytes[at..at + size];
        sets.push(Set {
            id: u32::from_le_bytes(r[8..12].try_into().unwrap()),
            group: u16::from_le_bytes(r[12..14].try_into().unwrap()),
            logical: r[14],
            core: r[15],
            class: r[18],
        });
        at += size;
    }
    sets
}

/// The main thread's sets and every other set: of the sets in group 0 whose
/// processors lie in `within`, the fastest class's; their highest-numbered
/// core with two or more processors, where there are six or more cores and
/// they have two processors a core. `None` otherwise.
fn pick(sets: &[Set], within: u64) -> Option<(Vec<u32>, Vec<u32>)> {
    let inside = |s: &&Set| s.group == 0 && s.logical < 64 && within & (1 << s.logical) != 0;
    let best = sets.iter().filter(inside).map(|s| s.class).max()?;
    let mut cores: Vec<(u8, usize)> = Vec::new();
    for s in sets.iter().filter(inside).filter(|s| s.class == best) {
        match cores.iter_mut().find(|c| c.0 == s.core) {
            Some(c) => c.1 += 1,
            None => cores.push((s.core, 1)),
        }
    }
    let logical: usize = cores.iter().map(|c| c.1).sum();
    if cores.len() < 6 || logical == cores.len() {
        return None;
    }
    let core = cores.iter().filter(|c| c.1 >= 2).map(|c| c.0).max()?;
    let is_own = |s: &Set| inside(&s) && s.class == best && s.core == core;
    let own: Vec<u32> = sets.iter().filter(|s| is_own(s)).map(|s| s.id).collect();
    let others: Vec<u32> = sets.iter().filter(|s| !is_own(s)).map(|s| s.id).collect();
    (!others.is_empty()).then_some((own, others))
}

/// A thread's own sets with the main thread's taken out: `None` where it has
/// none of them (or none of its own), or where nothing would remain.
fn without_own(current: &[u32], own: &[u32]) -> Option<Vec<u32>> {
    if !current.iter().any(|id| own.contains(id)) {
        return None;
    }
    let kept: Vec<u32> = current.iter().copied().filter(|id| !own.contains(id)).collect();
    (!kept.is_empty()).then_some(kept)
}

/// A host function, if the host has it.
fn api<T: Copy>(name: &str) -> Option<T> {
    let address = crate::host::function("kernel32.dll", name)?;
    // SAFETY: the caller names `T` as the function's signature.
    Some(unsafe { std::mem::transmute_copy::<usize, T>(&address) })
}

type GetSystemCpuSetInformation = extern "system" fn(*mut u8, u32, *mut u32, *mut c_void, u32) -> i32;
type SetProcessDefaultCpuSets = extern "system" fn(*mut c_void, *const u32, u32) -> i32;
type SetThreadSelectedCpuSets = extern "system" fn(*mut c_void, *const u32, u32) -> i32;
type GetThreadSelectedCpuSets = extern "system" fn(*mut c_void, *mut u32, u32, *mut u32) -> i32;
type Snapshot = extern "system" fn(u32, u32) -> *mut c_void;
type ThreadNext = extern "system" fn(*mut c_void, *mut ThreadEntry) -> i32;
type OpenThread = extern "system" fn(u32, i32, u32) -> *mut c_void;
type CloseHandle = extern "system" fn(*mut c_void) -> i32;
type CurrentProcess = extern "system" fn() -> *mut c_void;
type CurrentId = extern "system" fn() -> u32;

/// `THREADENTRY32`.
#[repr(C)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread: u32,
    process: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}

/// The system's CPU sets.
fn system_sets() -> Option<Vec<Set>> {
    let get: GetSystemCpuSetInformation = api("GetSystemCpuSetInformation")?;
    let process = api::<CurrentProcess>("GetCurrentProcess")?();
    let mut bytes = 0u32;
    get(std::ptr::null_mut(), 0, &mut bytes, process, 0);
    if bytes == 0 {
        return None;
    }
    let mut buffer = vec![0u8; bytes as usize];
    (get(buffer.as_mut_ptr(), bytes, &mut bytes, process, 0) != 0).then(|| parse(&buffer[..bytes as usize]))
}

/// Called first by the title's main thread, after its bind: with
/// `LARP_MAIN_CORE`, it takes a core of `within` (the processors the title's
/// threads run on) and every other thread is kept off it (the module's text).
pub(super) fn main_thread(within: u64) {
    if !wanted() {
        return;
    }
    let plan = system_sets().and_then(|sets| pick(&sets, within));
    let Some((own, others)) = plan else {
        tracing::info!(
            "thread placement: LARP_MAIN_CORE=1: no core of its own here (fewer than six cores of the best kind, \
             one hardware thread a core, or no CPU sets on this host)"
        );
        return;
    };
    let (Some(process_default), Some(select), Some(process), Some(thread), Some(current)) = (
        api::<SetProcessDefaultCpuSets>("SetProcessDefaultCpuSets"),
        api::<SetThreadSelectedCpuSets>("SetThreadSelectedCpuSets"),
        api::<CurrentProcess>("GetCurrentProcess"),
        api::<CurrentProcess>("GetCurrentThread"),
        api::<CurrentId>("GetCurrentThreadId"),
    ) else {
        return;
    };
    if process_default(process(), others.as_ptr(), others.len() as u32) == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "thread placement: LARP_MAIN_CORE=1: the host refused the process's CPU sets; nothing placed");
        return;
    }
    if select(thread(), own.as_ptr(), own.len() as u32) == 0 {
        // Nothing half done: the process's default goes back to none.
        process_default(process(), std::ptr::null(), 0);
        tracing::warn!(error = %std::io::Error::last_os_error(), "thread placement: LARP_MAIN_CORE=1: the host refused the main thread's CPU sets; nothing placed");
        return;
    }
    let main = current();
    tracing::info!(
        own = ?own,
        "thread placement: LARP_MAIN_CORE=1: the title's main thread has a core of its own; every other thread is kept \
         off it"
    );
    let started = std::thread::Builder::new().name("larp main core".into()).spawn(move || watch(main, own));
    if let Err(error) = started {
        tracing::warn!(%error, "thread placement: LARP_MAIN_CORE=1: no watcher; threads with CPU sets of their own are not checked");
    }
}

/// The watcher: takes the main thread's core out of other threads' own CPU
/// sets, every [`WATCH_EVERY`].
fn watch(main: u32, own: Vec<u32>) {
    const SNAP_THREAD: u32 = 4;
    // THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION.
    const ACCESS: u32 = 0x0800 | 0x0400;
    let (Some(snapshot), Some(first), Some(next), Some(open), Some(close), Some(get), Some(set), Some(pid)) = (
        api::<Snapshot>("CreateToolhelp32Snapshot"),
        api::<ThreadNext>("Thread32First"),
        api::<ThreadNext>("Thread32Next"),
        api::<OpenThread>("OpenThread"),
        api::<CloseHandle>("CloseHandle"),
        api::<GetThreadSelectedCpuSets>("GetThreadSelectedCpuSets"),
        api::<SetThreadSelectedCpuSets>("SetThreadSelectedCpuSets"),
        api::<CurrentId>("GetCurrentProcessId"),
    ) else {
        return;
    };
    let process = pid();
    let mut moved = 0u64;
    let mut ids = vec![0u32; 256];
    loop {
        std::thread::sleep(WATCH_EVERY);
        let snap = snapshot(SNAP_THREAD, 0);
        if snap.is_null() || snap as isize == -1 {
            continue;
        }
        let mut entry = ThreadEntry { size: size_of::<ThreadEntry>() as u32, usage: 0, thread: 0, process: 0, base_priority: 0, delta_priority: 0, flags: 0 };
        let mut more = first(snap, &mut entry) != 0;
        while more {
            if entry.process == process && entry.thread != main {
                let handle = open(ACCESS, 0, entry.thread);
                if !handle.is_null() {
                    let mut count = 0u32;
                    if get(handle, ids.as_mut_ptr(), ids.len() as u32, &mut count) != 0
                        && let Some(kept) = without_own(&ids[..count as usize], &own)
                        && set(handle, kept.as_ptr(), kept.len() as u32) != 0
                    {
                        moved += 1;
                        if moved.is_power_of_two() {
                            tracing::info!(moved, "thread placement: LARP_MAIN_CORE=1: threads with CPU sets of their own moved off the main thread's core");
                        }
                    }
                    close(handle);
                }
            }
            more = next(snap, &mut entry) != 0;
        }
        close(snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cores` cores of `per` processors, numbered in order, one class.
    fn cpu(cores: u8, per: u8, class: impl Fn(u8) -> u8) -> Vec<Set> {
        (0..cores * per)
            .map(|i| Set { id: 0x100 + u32::from(i), group: 0, logical: i, core: i / per, class: class(i / per) })
            .collect()
    }

    #[test]
    fn the_switch_reads_on_words_only() {
        assert!(wanted_for(Some("1")) && wanted_for(Some(" On ")));
        assert!(!wanted_for(Some("0")) && !wanted_for(Some("main")) && !wanted_for(None));
    }

    /// A Ryzen 5 (6 cores, SMT): the last core's two sets; the rest for
    /// everything else.
    #[test]
    fn a_six_core_with_smt_gives_its_last_core() {
        let (own, others) = pick(&cpu(6, 2, |_| 0), u64::MAX).expect("a core");
        assert_eq!(own, [0x10A, 0x10B]);
        assert_eq!(others.len(), 10);
    }

    /// Fewer than six cores, or one processor a core: nothing taken.
    #[test]
    fn small_or_single_threaded_cpus_keep_every_core() {
        assert!(pick(&cpu(5, 2, |_| 0), u64::MAX).is_none());
        assert!(pick(&cpu(8, 1, |_| 0), u64::MAX).is_none());
    }

    /// A 6P+8E hybrid (P-cores two processors, class 1): a P-core, never an
    /// E-core, and the E-cores stay with everything else.
    #[test]
    fn a_hybrid_gives_a_performance_core() {
        let mut sets = cpu(6, 2, |_| 1);
        sets.extend((12..20u8).map(|i| Set { id: 0x100 + u32::from(i), group: 0, logical: i, core: i - 6, class: 0 }));
        let (own, others) = pick(&sets, u64::MAX).expect("a P-core");
        assert_eq!(own, [0x10A, 0x10B]);
        assert_eq!(others.len(), 18);
    }

    /// A dual-CCD CPU bound to its first CCD (8 cores, processors 0-15): the
    /// core is taken there, not on the other CCD.
    #[test]
    fn the_core_is_one_the_title_runs_on() {
        let (own, _) = pick(&cpu(16, 2, |_| 0), 0xFFFF).expect("a core");
        assert_eq!(own, [0x10E, 0x10F]);
    }

    #[test]
    fn other_threads_lose_only_the_main_core() {
        let own = [0x10A, 0x10B];
        assert_eq!(without_own(&[0x106, 0x107, 0x10A, 0x10B], &own), Some(vec![0x106, 0x107]));
        assert_eq!(without_own(&[0x100, 0x101], &own), None, "not on the core: left as it is");
        assert_eq!(without_own(&[0x10A], &own), None, "only the core: left rather than unplaced");
        assert_eq!(without_own(&[], &own), None, "no sets of its own: the process's default keeps it off");
    }

    /// Two records as the host lays them out (32 bytes each).
    #[test]
    fn the_hosts_records_are_read() {
        let mut bytes = Vec::new();
        for (id, logical, core, class) in [(0x100u32, 0u8, 0u8, 1u8), (0x101, 1, 0, 1)] {
            let mut r = [0u8; 32];
            r[0..4].copy_from_slice(&32u32.to_le_bytes());
            r[8..12].copy_from_slice(&id.to_le_bytes());
            (r[14], r[15], r[18]) = (logical, core, class);
            bytes.extend_from_slice(&r);
        }
        assert_eq!(
            parse(&bytes),
            [Set { id: 0x100, group: 0, logical: 0, core: 0, class: 1 }, Set { id: 0x101, group: 0, logical: 1, core: 0, class: 1 }]
        );
    }
}

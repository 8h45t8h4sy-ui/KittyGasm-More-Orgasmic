//! Pinning the layer's background pools to the host's lesser cores.
//!
//! On a hybrid host (performance and efficiency cores) the title's threads
//! and the layer's frame threads are bound to the better cores
//! (`larp_hle`'s placement module). Everything else the layer starts - the
//! pipeline workers, the shadow wide-refresh workers, the DirectStorage
//! workers, the reaper - normally runs on every processor the process was
//! started with, so on a sampler those pools are seen competing with the
//! title on the same few physical cores while the lesser cores idle.
//!
//! [`pin_current_thread_to_lesser_cores`] is called once, as each such
//! background thread starts, and binds that thread - only that thread - to
//! the processors of the host's cores below its fastest efficiency class
//! ([`lesser_cores_mask`]). It never touches a title thread or a frame
//! thread: those callers do not call it, and the shadow workers call it
//! after the frame-thread binding that runs first.
//!
//! Safety, in order:
//! - Not Windows, `LARP_WORKER_PLACEMENT=off`, a host whose cores are all
//!   one class, a host described in more than one processor group, or a
//!   failed topology query: nothing is pinned, ever. There is deliberately
//!   no fallback to guessing processor numbers: logical numbering is not
//!   guaranteed to put the lesser cores last, so a guess could pin workers
//!   onto the title's cores.
//! - A thread affinity mask must lie inside its process's mask. If the
//!   lesser cores are already inside the process mask (an all-cores
//!   launcher), the thread is bound straight to them.
//! - If a launcher started the process on the better cores only, the
//!   lesser mask lies wholly outside the process mask and the thread bind
//!   would be refused. Once per process the process mask is then widened
//!   to include the lesser cores (unless `LARP_CORES=free` was asked for),
//!   the widening is logged, and the calling thread is bound. Widening
//!   binds nothing: every already-bound thread keeps its mask, and threads
//!   a title image creates keep the placement module's own binding; it
//!   only makes the lesser cores available to the scheduler for threads
//!   nobody has placed.
//! - If the widening is refused (a job object, a host that will not), or
//!   the host will not say the process mask, the thread keeps the process
//!   mask: the pools run where they ran before this existed.

use std::sync::OnceLock;

/// Percentage (0..=100) of efficiency (lesser-class) physical cores lent to
/// title + async frame threads via `LARP_CORES_E_SHARE`, keeping the remaining
/// efficiency cores dedicated to background pools (DirectStorage streaming,
/// shadow refresh, reaper) with zero overlap. Ignored when `LARP_CORES` is
/// `free` or `title`.
/// `(fast physical cores, lesser physical cores)` in processor group 0
/// (`(0, 0)` where the topology is not known or spans groups): whether the
/// title's compute queue goes to a true host compute queue
/// (`LARP_ASYNC_COMPUTE`, auto) depends on it.
pub fn host_core_counts() -> (usize, usize) {
    static COUNTS: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
    *COUNTS.get_or_init(imp::core_counts)
}

pub fn e_core_share_percent() -> u32 {
    static SHARE: OnceLock<u32> = OnceLock::new();
    *SHARE.get_or_init(|| {
        let cores_mode = std::env::var("LARP_CORES").ok().unwrap_or_default();
        let cores_mode = cores_mode.trim();
        if cores_mode.eq_ignore_ascii_case("free") || cores_mode.eq_ignore_ascii_case("title") {
            return 0;
        }
        std::env::var("LARP_CORES_E_SHARE")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|v| v.min(100))
            .unwrap_or(0)
    })
}

/// Efficiency-core mask lent to title + async frame threads (`LARP_CORES_E_SHARE`),
/// disjoint from [`lesser_cores_mask`] whenever more than one lesser core exists
/// and `0 < share < 100`.
pub fn overflow_lesser_cores_mask() -> Option<usize> {
    static OVERFLOW: OnceLock<Option<usize>> = OnceLock::new();
    *OVERFLOW.get_or_init(|| {
        let (ov, _) = imp::split(e_core_share_percent())?;
        (ov != 0).then_some(ov)
    })
}

/// The mask of the host's processors reserved for background pools (DirectStorage
/// streaming workers, shadow refresh, reaper) in processor group 0. When
/// `LARP_CORES_E_SHARE` lends a portion of efficiency cores to the title/frame
/// threads, this mask holds the remaining efficiency cores so background workers
/// stay completely disjoint from game/async threads. `None` where there is no
/// lesser class, the host is not described in one group, the query fails, or
/// `LARP_WORKER_PLACEMENT=off` was asked for. Asked once, then kept.
pub fn lesser_cores_mask() -> Option<usize> {
    static LESSER: OnceLock<Option<usize>> = OnceLock::new();
    *LESSER.get_or_init(|| {
        if std::env::var("LARP_WORKER_PLACEMENT").ok().as_deref().map(str::trim) == Some("off") {
            None
        } else {
            let (_, bg) = imp::split(e_core_share_percent())?;
            (bg != 0).then_some(bg)
        }
    })
}

/// Binds the calling thread to [`lesser_cores_mask`], widening the process
/// mask once if a launcher excluded those processors from it (the module's
/// text). A no-op where there is nothing to bind to or the host refuses;
/// never fails the caller.
pub fn pin_current_thread_to_lesser_cores() {
    imp::pin();
}

/// Binds the calling thread to the lesser cores (`true`, as
/// [`pin_current_thread_to_lesser_cores`]) or back to every processor of
/// the process (`false`). For a pool whose work is what the player waits on
/// at some times (the pipeline workers while the cache is built) and
/// background work at others. A no-op where there is no lesser class or
/// the host refuses; never fails the caller.
pub fn place_current_thread(on_lesser: bool) {
    if on_lesser { imp::pin() } else { imp::unpin() }
}

/// `LARP_WORKER_PLACEMENT=always`: pools that may use every core at some
/// times ([`place_current_thread`]) stay on the lesser cores throughout, as
/// before that existed.
pub fn placement_always() -> bool {
    static ALWAYS: OnceLock<bool> = OnceLock::new();
    *ALWAYS.get_or_init(|| {
        std::env::var("LARP_WORKER_PLACEMENT").ok().as_deref().map(str::trim) == Some("always")
    })
}

/// The lesser mask out of `(efficiency class, processors)` per core: every
/// class below the fastest, or `None` where the host has one class (or no
/// core names a processor).
#[cfg_attr(not(test), allow(dead_code))]
fn mask_below_fastest(cores: &[(u8, usize)]) -> Option<usize> {
    let (_, bg) = split_lesser_cores(cores, 0)?;
    (bg != 0).then_some(bg)
}

/// Splits lesser-class physical cores into `(overflow_for_game, reserved_for_background)`.
/// Each entry's processor mask is kept whole (SMT siblings stay together).
/// Highest-class lesser cores (then lowest logical CPU index) go to `overflow_for_game`;
/// the remaining lesser cores go exclusively to `reserved_for_background` so DirectStorage
/// streaming and other background pools never compete with title/async threads.
fn split_lesser_cores(cores: &[(u8, usize)], share_pct: u32) -> Option<(usize, usize)> {
    let fastest = cores.iter().map(|core| core.0).max()?;
    let mut lesser: Vec<(u8, usize)> = cores
        .iter()
        .copied()
        .filter(|core| core.0 < fastest && core.1 != 0)
        .collect();
    if lesser.is_empty() {
        return None;
    }
    lesser.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.trailing_zeros().cmp(&b.1.trailing_zeros())));
    let all_lesser = lesser.iter().fold(0usize, |all, core| all | core.1);
    let share = share_pct.min(100);
    if share == 0 {
        return Some((0, all_lesser));
    }
    if share >= 100 {
        return Some((all_lesser, all_lesser));
    }
    let n = lesser.len();
    let mut take = (n * share as usize).div_ceil(100);
    if n > 1 {
        take = take.clamp(1, n - 1);
    } else {
        take = 1;
    }
    let overflow = lesser[..take].iter().fold(0usize, |all, core| all | core.1);
    let reserved = lesser[take..].iter().fold(0usize, |all, core| all | core.1);
    let bg = if reserved != 0 { reserved } else { all_lesser };
    Some((overflow, bg))
}

#[cfg(windows)]
mod imp {
    use super::split_lesser_cores;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetProcessAffinityMask,
        SetThreadAffinityMask,
    };

    /// `RelationProcessorCore` entries, as `(efficiency class, mask)` per
    /// core in group 0; `None` where the host would not describe itself,
    /// or describes its processors in more than one group.
    pub(super) fn core_counts() -> (usize, usize) {
        let Some(cores) = classed_cores() else { return (0, 0) };
        let Some(fastest) = cores.iter().map(|c| c.0).max() else { return (0, 0) };
        let fast = cores.iter().filter(|c| c.0 == fastest && c.1 != 0).count();
        let lesser = cores.iter().filter(|c| c.0 < fastest && c.1 != 0).count();
        (fast, lesser)
    }

    fn classed_cores() -> Option<Vec<(u8, usize)>> {
        // SAFETY: plain queries on buffers this function owns. The size is
        // asked for first (it comes back in `len`), then the entries are
        // walked by each entry's own `size`, copying the fields this
        // module reads; a malformed walk gives up rather than guessing.
        unsafe {
            let mut len = 0u32;
            let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len);
            if len == 0 {
                return None;
            }
            let mut words = vec![0u64; len.div_ceil(8) as usize];
            let buffer = words.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
            if GetLogicalProcessorInformationEx(RelationProcessorCore, buffer, &mut len) == 0 {
                return None;
            }
            let total = len as usize;
            let mut cores = Vec::new();
            let mut at = 0usize;
            while at + 8 <= total {
                let entry = buffer.byte_add(at);
                let size = (*entry).Size as usize;
                if size < 8 || at + size > total {
                    return None;
                }
                if (*entry).Relationship == RelationProcessorCore {
                    let processor = (*entry).Anonymous.Processor;
                    if processor.GroupCount != 1 || processor.GroupMask[0].Group != 0 {
                        return None;
                    }
                    if processor.GroupMask[0].Mask != 0 {
                        cores.push((processor.EfficiencyClass, processor.GroupMask[0].Mask));
                    }
                }
                at += size;
            }
            Some(cores)
        }
    }

    pub(super) fn split(share_pct: u32) -> Option<(usize, usize)> {
        split_lesser_cores(&classed_cores()?, share_pct)
    }

    /// Whether the process mask was widened to include the lesser cores,
    /// asked once: under `LARP_CORES=free` nothing is widened (the user
    /// asked for no placement), and a mask reaching outside the system
    /// mask is refused rather than handed to the host.
    fn widened(process_mask: usize, lesser: usize, system_mask: usize) -> bool {
        static WIDENED: OnceLock<bool> = OnceLock::new();
        *WIDENED.get_or_init(|| {
            if std::env::var("LARP_CORES").ok().as_deref().map(str::trim) == Some("free") {
                return false;
            }
            let widened = process_mask | lesser;
            // SAFETY: a plain call on our own process; the mask handed over
            // is the current one with the lesser cores added, none outside
            // the system's.
            let done = widened & !system_mask == 0
                && unsafe { SetProcessAffinityMask(GetCurrentProcess(), widened) } != 0;
            if done {
                tracing::info!(
                    from = format!("{process_mask:#x}"),
                    to = format!("{widened:#x}"),
                    "worker placement: the process was started without the host's lesser cores, so its \
                     processors were widened to include them; no thread is bound by this, the background \
                     pools bind themselves to the lesser cores as they start (LARP_WORKER_PLACEMENT=off \
                     turns this off)"
                );
            }
            done
        })
    }

    pub(super) fn pin() {
        let Some(lesser) = super::lesser_cores_mask() else { return };
        // SAFETY: plain queries and binds on this thread and the process.
        // Every refusal (a nonzero result is a previous mask, zero is a
        // refusal) leaves this thread on the process mask, as it was.
        unsafe {
            let (mut process_mask, mut system_mask) = (0usize, 0usize);
            if GetProcessAffinityMask(GetCurrentProcess(), &mut process_mask, &mut system_mask) == 0 {
                return;
            }
            let target = match lesser & process_mask {
                0 if widened(process_mask, lesser, system_mask) => lesser,
                0 => return,
                inside => inside,
            };
            if SetThreadAffinityMask(GetCurrentThread(), target) != 0 {
                static SAID: OnceLock<()> = OnceLock::new();
                let _ = SAID.get_or_init(|| {
                    tracing::info!(
                        mask = format!("{target:#x}"),
                        "worker placement: the layer's background pools are bound to the host's lesser cores as they start"
                    );
                });
            } else {
                static SAID: OnceLock<()> = OnceLock::new();
                let _ = SAID.get_or_init(|| {
                    tracing::warn!(
                        error = %std::io::Error::last_os_error(),
                        "worker placement: the host refused to bind a background pool thread to the lesser cores; it runs on the process's processors"
                    );
                });
            }
        }
    }

    /// Binds the calling thread back to the process's processors (every
    /// core it may use). Only where there is a lesser class to undo.
    pub(super) fn unpin() {
        if super::lesser_cores_mask().is_none() {
            return;
        }
        // SAFETY: plain queries and a bind on this thread; a refusal leaves
        // the thread where it was.
        unsafe {
            let (mut process_mask, mut system_mask) = (0usize, 0usize);
            if GetProcessAffinityMask(GetCurrentProcess(), &mut process_mask, &mut system_mask) == 0 || process_mask == 0 {
                return;
            }
            let _ = SetThreadAffinityMask(GetCurrentThread(), process_mask);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn core_counts() -> (usize, usize) {
        (0, 0)
    }

    pub(super) fn split(_share_pct: u32) -> Option<(usize, usize)> {
        None
    }

    pub(super) fn pin() {}

    pub(super) fn unpin() {}
}

#[cfg(test)]
mod tests {
    use super::{mask_below_fastest, split_lesser_cores};

    #[test]
    fn hybrid_host() {
        // Efficiency class 2 (the better cores) and 1, as on an i5-13400:
        // six two-thread performance cores, four efficiency cores.
        let cores = [(2, 0x0FFF), (1, 0xF000)];
        assert_eq!(mask_below_fastest(&cores), Some(0xF000));
        // Per-core entries, in any order, union to the same mask.
        let each = [(1, 0x1000), (2, 0x0003), (1, 0x2000), (2, 0x000C), (1, 0x4000), (1, 0x8000)];
        assert_eq!(mask_below_fastest(&each), Some(0xF000));
    }

    #[test]
    fn uniform_or_empty_host() {
        assert_eq!(mask_below_fastest(&[(1, 0xFFFF)]), None);
        assert_eq!(mask_below_fastest(&[]), None);
        // A lesser class naming no processor binds nothing.
        assert_eq!(mask_below_fastest(&[(2, 0xFFFF), (1, 0)]), None);
    }

    #[test]
    fn every_class_below_the_fastest() {
        let cores = [(3, 0x003F), (2, 0x00C0), (1, 0xFF00)];
        assert_eq!(mask_below_fastest(&cores), Some(0xFFC0));
    }

    #[test]
    fn disjoint_e_core_split_8p_16e() {
        // Core Ultra 7 270K Plus style: P-cores 0,1,10-13,22,23; E-cores 2-9,14-21.
        let p_bits = [0u32, 1, 10, 11, 12, 13, 22, 23];
        let e_bits = [2u32, 3, 4, 5, 6, 7, 8, 9, 14, 15, 16, 17, 18, 19, 20, 21];
        let mut cores = Vec::new();
        for b in p_bits {
            cores.push((1u8, 1usize << b));
        }
        for b in e_bits {
            cores.push((0u8, 1usize << b));
        }

        // 0% -> game gets 0 E-cores, background gets all 16 E-cores.
        let (ov0, bg0) = split_lesser_cores(&cores, 0).unwrap();
        assert_eq!(ov0, 0);
        assert_eq!(bg0.count_ones(), 16);

        // 25% -> game gets first 4 E-cores (2..=5), background gets remaining 12 E-cores, zero overlap!
        let (ov25, bg25) = split_lesser_cores(&cores, 25).unwrap();
        assert_eq!(ov25.count_ones(), 4);
        assert_eq!(bg25.count_ones(), 12);
        assert_eq!(ov25 & bg25, 0);
        assert_eq!(ov25 | bg25, bg0);

        // 50% -> 8 E-cores overflow, 8 E-cores background, zero overlap!
        let (ov50, bg50) = split_lesser_cores(&cores, 50).unwrap();
        assert_eq!(ov50.count_ones(), 8);
        assert_eq!(bg50.count_ones(), 8);
        assert_eq!(ov50 & bg50, 0);

        // 75% -> 12 E-cores overflow, 4 E-cores background, zero overlap!
        let (ov75, bg75) = split_lesser_cores(&cores, 75).unwrap();
        assert_eq!(ov75.count_ones(), 12);
        assert_eq!(bg75.count_ones(), 4);
        assert_eq!(ov75 & bg75, 0);
    }

    #[test]
    fn disjoint_e_core_split_small_hybrid() {
        // 6P + 4E (e.g. i5-12600K)
        let cores = [
            (1, 0x0003), (1, 0x000C), (1, 0x0030), (1, 0x00C0), (1, 0x0300), (1, 0x0C00),
            (0, 0x1000), (0, 0x2000), (0, 0x4000), (0, 0x8000),
        ];
        let (ov25, bg25) = split_lesser_cores(&cores, 25).unwrap();
        assert_eq!(ov25.count_ones(), 1);
        assert_eq!(bg25.count_ones(), 3);
        assert_eq!(ov25 & bg25, 0);
    }
}

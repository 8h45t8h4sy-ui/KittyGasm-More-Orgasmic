//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.
//!
//! **Two pools** (larp #5400). The heaps above are in the card's memory,
//! for copies shaders see there: memory the GPU owns, and buffer objects'
//! uploaded copies that must start zeroed (`crate::shadow`). Mirrored
//! copies of title buffers of 1 MiB or less, which the CPU maps and writes,
//! are placed the same way in heaps of the PC's memory (write-back, as
//! their committed buffers were), counted apart. A heap is made with the
//! pool's lock let go, so placers do not wait on the kernel behind it; the
//! one that finds a heap installed meanwhile places there and lets its own
//! go. `LARP_OWNED_SLAB=0` commits every copy of both pools on its own.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_HEAP_TYPE_DEFAULT, D3D12_MEMORY_POOL_L0,
    ID3D12Heap,
};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// The largest copy placed: one heap holds 16 of them at least.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;

/// The bytes of copies placed and alive, and of the heaps that hold them
/// (with the one placed in now).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
}

/// The card's pool's.
static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// The PC's pool's (mirrored copies).
static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(HEAP, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= HEAP).then_some((at, end))
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept.
fn may_grow(live: u64, kept: u64, size: u64) -> bool {
    kept.saturating_add(HEAP)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

/// What the heap placed in now answers a copy.
enum Fit<H> {
    /// Placed in it.
    Placed((H, u64, Placed)),
    /// It has no room and no heap may be made: the copy is committed.
    Refused,
    /// It has no room and a new heap may be made.
    Grow,
}

impl<H: Clone> Slabs<H> {
    /// Places `bytes` (on [`ALIGN`]) in the heap placed in now. Without
    /// room there, that heap is let go if no copy is in it any more, so its
    /// share of `Counts::kept` is given back before [`may_grow`] asks (the
    /// heap is returned, to be dropped with the lock let go); one with
    /// copies in it stays the heap placed in until another is made, for
    /// smaller copies.
    fn try_place(&mut self, bytes: u64) -> (Fit<H>, Option<H>) {
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit(n.next, bytes)
        {
            n.next = end;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                book: n.book.clone(),
                bytes,
            };
            return (Fit::Placed((n.heap.clone(), at, placed)), None);
        }
        let empty = if self.now.as_ref().is_some_and(|n| Arc::strong_count(&n.book) == 1) {
            self.now.take().map(|n| n.heap)
        } else {
            None
        };
        let answer = if may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes) {
            Fit::Grow
        } else {
            Fit::Refused
        };
        (answer, empty)
    }

    /// After [`Fit::Grow`], with `heap` made while the lock was let go:
    /// asks again, as another placer may have installed a heap meanwhile
    /// (placed there) or copies may have been placed past the bound (the
    /// copy is committed); else `heap` becomes the heap placed in. Returns
    /// the place and the heaps to drop with the lock let go (`heap` if not
    /// taken, the heap placed in before).
    fn install(&mut self, bytes: u64, heap: H) -> (Option<(H, u64, Placed)>, Vec<H>) {
        let (answer, empty) = self.try_place(bytes);
        let mut gone: Vec<H> = empty.into_iter().collect();
        let counts = self.counts;
        let Fit::Grow = answer else {
            gone.push(heap);
            return (if let Fit::Placed(placed) = answer { Some(placed) } else { None }, gone);
        };
        let Some((at, end)) = fit(0, bytes) else {
            gone.push(heap);
            return (None, gone);
        };
        // The heap placed in before is let go here: the copies in it hold it.
        gone.extend(self.now.take().map(|n| n.heap));
        counts.kept.fetch_add(HEAP, Relaxed);
        let book = Arc::new(Book { counts });
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            next: end,
            book,
        });
        (Some((heap, at, placed)), gone)
    }

    /// [`place_in`] for one placer (the tests).
    #[cfg(test)]
    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        match self.try_place(bytes).0 {
            Fit::Placed(placed) => Some(placed),
            Fit::Refused => None,
            Fit::Grow => self.install(bytes, make()?).0,
        }
    }
}

/// A heap of `slabs` and an offset in it, never placed before, for a
/// buffer of `size` bytes, and the place to keep with the copy; `None` for
/// a copy to commit on its own. A new heap is made by `make` with the lock
/// let go, and heaps let go are dropped with it let go.
fn place_in<H: Clone>(slabs: &Mutex<Slabs<H>>, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let bytes = size.next_multiple_of(ALIGN);
    let (answer, empty) = slabs.lock().unwrap_or_else(|e| e.into_inner()).try_place(bytes);
    drop(empty);
    match answer {
        Fit::Placed(placed) => return Some(placed),
        Fit::Refused => return None,
        Fit::Grow => {}
    }
    let heap = make()?;
    let (placed, gone) = slabs.lock().unwrap_or_else(|e| e.into_inner()).install(bytes, heap);
    drop(gone);
    placed
}

static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &COUNTS,
    now: None,
});

static SHARED_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &SHARED_COUNTS,
    now: None,
});

/// A heap in the card's memory and an offset in it, never placed before,
/// for a buffer of `size` bytes, and the place to keep with the copy;
/// `None` for a copy to commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    if !on() {
        return None;
    }
    place_in(&SLABS, size, || {
        make(
            D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            crate::residency::Priority::Elevated,
            &COUNTS,
            "host copies of memory the GPU owns",
        )
    })
}

/// [`place`] for a mirrored copy: a heap in the PC's memory that the CPU
/// maps (write-back, as `crate::host::Host::shared_buffer`'s).
pub(crate) fn place_shared(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    if !on() {
        return None;
    }
    place_in(&SHARED_SLABS, size, || {
        make(
            D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            crate::residency::Priority::Low,
            &SHARED_COUNTS,
            "host copies of title buffers, mapped",
        )
    })
}

/// `LARP_OWNED_SLAB=0` (or `off`/`false`/`no`): every such copy committed
/// on its own, as before (rdna2-hybrid valve for A/B; read once).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_OWNED_SLAB").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        });
        tracing::info!(on, "host copies: small ones placed in shared heaps (LARP_OWNED_SLAB)");
        on
    })
}

/// A heap of [`HEAP`] bytes with `properties`, at the residency `priority`
/// the committed copies it stands for had; `label` names its pool.
fn make(
    properties: D3D12_HEAP_PROPERTIES,
    priority: crate::residency::Priority,
    counts: &Counts,
    label: &'static str,
) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: properties,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), label, "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::residency::set_heap(&host.device, &heap, priority);
    crate::host::name(&heap, || label.to_owned());
    tracing::debug!(
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = (counts.kept.load(Relaxed) + HEAP) >> 20,
        "host copies: a heap made for {label}"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }
    /// Two placers miss at once and each makes a heap with the lock let go:
    /// the first installs its heap, the second places in it and lets its
    /// own go.
    #[test]
    fn a_heap_made_meanwhile_is_placed_in_and_the_spare_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        assert!(matches!(slabs.try_place(ALIGN), (Fit::Grow, None)));
        assert!(matches!(slabs.try_place(ALIGN), (Fit::Grow, None)));
        let (first, gone) = slabs.install(ALIGN, 1);
        let first = first.unwrap();
        assert_eq!((first.0, first.1, gone), (1, 0, vec![]));
        let (second, gone) = slabs.install(ALIGN, 2);
        let second = second.unwrap();
        assert_eq!((second.0, second.1, gone), (1, ALIGN, vec![2]));
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (2 * ALIGN, HEAP));
    }

    /// A full heap with copies in it stays the heap placed in while no heap
    /// may be made; one with none is let go, and its share given back,
    /// before the bound is asked.
    #[test]
    fn a_full_heap_is_kept_while_copies_are_in_it_and_let_go_when_empty() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut copies = Vec::new();
        for _ in 0..HEAP / LARGEST {
            copies.push(slabs.place(LARGEST, || Some(7)).unwrap());
        }
        // Past the bound: refused, the full heap still the one placed in.
        c.kept.fetch_add(2 * HEAP + SLACK, Relaxed);
        assert!(matches!(slabs.try_place(ALIGN), (Fit::Refused, None)));
        assert_eq!(slabs.now.as_ref().map(|n| n.heap), Some(7));
        // Its copies gone: let go (returned to drop), its share given back.
        drop(copies);
        let (answer, empty) = slabs.try_place(ALIGN);
        assert!(matches!(answer, Fit::Refused));
        assert_eq!(empty, Some(7));
        assert!(slabs.now.is_none());
        assert_eq!(c.kept.load(Relaxed), 2 * HEAP + SLACK);
    }

    /// Placers on several threads at once: every copy is placed once at a
    /// range no other copy has, and the counts come back to nothing.
    #[test]
    fn placers_at_once_never_share_a_range() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });
        let made = AtomicU64::new(0);
        let places = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        (0..500)
                            .map(|i| {
                                let size = [ALIGN, 3 * ALIGN, LARGEST][i % 3];
                                place_in(&slabs, size, || Some(made.fetch_add(1, Relaxed) as u32)).unwrap()
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            threads.into_iter().flat_map(|t| t.join().unwrap()).collect::<Vec<_>>()
        });
        let mut ranges: Vec<_> = places.iter().map(|(h, at, p)| (*h, *at, *at + p.bytes)).collect();
        ranges.sort();
        for pair in ranges.windows(2) {
            assert!(pair[0].0 != pair[1].0 || pair[0].2 <= pair[1].1, "{pair:?}");
        }
        drop(places);
        drop(slabs);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (0, 0));
    }

    /// The two pools count apart.
    #[test]
    fn the_pools_count_apart() {
        let card = (COUNTS.live.load(Relaxed), COUNTS.kept.load(Relaxed));
        let slabs = Mutex::new(Slabs::<u32> {
            counts: &SHARED_COUNTS,
            now: None,
        });
        let placed = place_in(&slabs, ALIGN, || Some(3)).unwrap();
        assert_eq!((COUNTS.live.load(Relaxed), COUNTS.kept.load(Relaxed)), card);
        assert!(SHARED_COUNTS.live.load(Relaxed) >= ALIGN);
        assert!(SHARED_COUNTS.kept.load(Relaxed) >= HEAP);
        drop((placed, slabs));
    }

    /// Copies placed in both pools as `crate::shadow` places them (an
    /// unordered-access buffer in the card's memory; a mapped one in the
    /// PC's), held by their heaps, past more than one heap each, then let
    /// go out of order: each mapped one starts zeroed and the debug layer
    /// reports no error. Run alone: the host is made with the debug layer
    /// on, and the pools' counts are the process's.
    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools); run alone"]
    fn copies_placed_in_both_pools_start_zeroed_and_draw_no_error() {
        use windows::core::Interface;
        // SAFETY: set before the host is made, on the one test thread that uses it.
        unsafe { std::env::set_var("LARP_D3D12_DEBUG", "1") };
        let host = crate::host::host().expect("a D3D12 host");
        let _ = host.log_messages();
        let sizes = [ALIGN, 300 << 10, LARGEST, 5 << 10, 700 << 10];
        let (mut card_heaps, mut shared_heaps) = (Vec::<usize>::new(), Vec::<usize>::new());
        let mut copies = Vec::new();
        for i in 0..48 {
            let size = sizes[i % sizes.len()];
            let (heap, offset, placed) = place(size).expect("a heap in the card's memory");
            let buffer = host.uav_buffer_from(&heap, offset, size).expect("a placed buffer");
            assert!(crate::poolheap::hold(&buffer, &heap));
            if !card_heaps.contains(&(heap.as_raw() as usize)) {
                card_heaps.push(heap.as_raw() as usize);
            }
            copies.push((buffer, placed));
            let (heap, offset, placed) = place_shared(size).expect("a heap in the PC's memory");
            let (buffer, data) = host.shared_buffer_from(&heap, offset, size).expect("a placed mapped buffer");
            assert!(crate::poolheap::hold(&buffer, &heap));
            // SAFETY: the mapping covers `size` bytes.
            let bytes = unsafe { std::slice::from_raw_parts_mut(data, size as usize) };
            assert!(bytes.iter().all(|&b| b == 0), "copy {i} did not start zeroed");
            bytes.fill(i as u8 + 1);
            if !shared_heaps.contains(&(heap.as_raw() as usize)) {
                shared_heaps.push(heap.as_raw() as usize);
            }
            copies.push((buffer, placed));
        }
        assert!(card_heaps.len() > 1 && shared_heaps.len() > 1, "{card_heaps:?} {shared_heaps:?}");
        assert_eq!(host.log_messages(), None, "placing");
        let mut rest = Vec::new();
        for (i, copy) in copies.into_iter().enumerate() {
            if i % 3 == 0 {
                drop(copy);
            } else {
                rest.push(copy);
            }
        }
        while let Some(copy) = rest.pop() {
            drop(copy);
        }
        // A copy placed after others were let go starts zeroed too.
        let (heap, offset, _placed) = place_shared(ALIGN).expect("a heap in the PC's memory");
        let (_buffer, data) = host.shared_buffer_from(&heap, offset, ALIGN).expect("a placed mapped buffer");
        // SAFETY: the mapping covers `ALIGN` bytes.
        assert!(unsafe { std::slice::from_raw_parts(data, ALIGN as usize) }.iter().all(|&b| b == 0));
        assert_eq!(host.log_messages(), None, "letting go");
        // SAFETY: the device made above.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        // The control, last: a placement off 64 KiB, which the layer reports.
        let (heap, offset, _placed) = place(ALIGN).expect("a heap in the card's memory");
        assert!(host.uav_buffer_from(&heap, offset + 256, ALIGN).is_none());
        assert!(host.log_messages().is_some(), "the debug layer is not on: the test told nothing");
    }

    /// What a copy costs on this machine's card: a committed buffer against
    /// one placed here, for each pool (the cost an aim's streaming burst
    /// pays per copy on the thread that binds it). Prints the times.
    #[test]
    #[ignore = "benchmark; requires D3D12; run alone, with the game closed"]
    fn placed_copies_against_committed_ones() {
        let host = crate::host::host().expect("a D3D12 host");
        const N: usize = 300;
        let sizes = [ALIGN, 256 << 10, LARGEST];
        let micros = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e6 / N as f64;
        for (pool, shared) in [("card", false), ("PC, mapped", true)] {
            let mut kept = Vec::new();
            let t = std::time::Instant::now();
            for i in 0..N {
                let size = sizes[i % sizes.len()];
                if shared {
                    kept.push(host.shared_buffer(crate::hostmem::Pool::Copies, size).expect("committed").0);
                } else {
                    kept.push(host.uav_buffer(crate::hostmem::Pool::Copies, size).expect("committed"));
                }
            }
            let committed = micros(t);
            drop(kept);
            let mut kept = Vec::new();
            let t = std::time::Instant::now();
            for i in 0..N {
                let size = sizes[i % sizes.len()];
                let (heap, offset, placed) = if shared { place_shared(size) } else { place(size) }.expect("placed");
                let buffer = if shared {
                    host.shared_buffer_from(&heap, offset, size).expect("placed").0
                } else {
                    host.uav_buffer_from(&heap, offset, size).expect("placed")
                };
                assert!(crate::poolheap::hold(&buffer, &heap));
                kept.push((buffer, placed));
            }
            let placed = micros(t);
            println!("{pool}: committed {committed:.0} us a copy, placed {placed:.0} us a copy (heap making included), {N} copies of 64 KiB to 1 MiB");
        }
    }
}

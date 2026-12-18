//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! By default, a graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with. Set `keep_graphics_pipelines = on` or
//! `LARP_KEEP_GRAPHICS_PIPELINES=1` to retain those pipelines through first use.
//!
//! With `LARP_KEEP_DRAWN_PIPELINES=<N>` (2,343 by default) the graphics
//! pipelines draws use are cycled through a live set ([`Live`],
//! [`cycle`]): every one an earlier run drew is made at the start, its
//! translation and blob kept in memory (`super::blobs::holding`), and the
//! first N of them stay live; one drawn in play goes live, and while more
//! than the cap are, those no draw used for the longest are let go again,
//! never one used in the last [`CYCLE_PROTECT_FRAMES`] frames of play
//! ([`PlayClock`]: a pause menu ages nothing). The cap is N at most, and
//! lower, down to half of it, while play needs fewer ([`Adapt`],
//! [`next_cap`]), and
//! one let go drawn again brings back with it those that came back after it
//! before (`super::follow`, [`note_return`]). Compute
//! pipelines, quad mask variants, those whose loss lasts and, except on
//! AMD, mesh pipelines are not cycled: they stay once made
//! ([`cycles_for`]).
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]). With `LARP_DEFER_CACHED_COMPUTE=1`
//! and a supported title watchdog, an existing cached compute pipeline is
//! loaded on first dispatch. Newly compiled compute pipelines stay resident.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    /// The worker making it now, as its index plus one; 0 while no worker
    /// is ([`Queue::pop`] sets it, the worker clears it when done): whose
    /// priority a thread that waits for it raises ([`boost_maker`]).
    maker: AtomicU32,
    made: OnceLock<Option<HostPipeline>>,
    /// The host pipeline while it is live in the cycled set ([`Live`]):
    /// `made` is never set for one that cycles.
    live: Live<HostPipeline>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Created by the title during its world's load (after the menu's hold,
    /// before the render phases): made and kept, since the world draws it
    /// within seconds ([`created`]).
    world: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// First title frame in which a budgeted wait (`LARP_PIPELINE_WAIT_MS`)
    /// dropped a draw with this pipeline (`u64::MAX` while never dropped).
    /// Tracking the frame instead of a boolean prevents same-frame repeats
    /// (including zero-budget returns) from escalating immediately into an
    /// unbounded `wait_for` / inline `claim()` while a worker is building the
    /// PSO, while preserving next-frame full-wait protection (#335).
    dropped_frame: AtomicU64,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let described = graphics.as_deref().map(GraphicsState::describe);
        Self::new_described(shaders, graphics, described.as_deref().unwrap_or(""))
    }

    pub(crate) fn new_described(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Arc<GraphicsState>>,
        described: &str,
    ) -> Pending {
        let key = key_of_described(shaders.iter().map(|s| (s.stage, s.hash.as_str())), described);
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            live: Live::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_frame: AtomicU64::new(u64::MAX),
            base: None,
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            live: Live::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_frame: AtomicU64::new(u64::MAX),
            base: Some(base.clone()),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.is_made() {
            return;
        }
        // The driver's compiler crashed on this pipeline before: never made,
        // without waking a worker. Ported from RedHex, from eikkapine/jaxe
        // amd 09023980 (larp #208: amdxc64.dll+0x861b9f).
        if is_bad_key(&self.key) {
            SKIPPED_BAD.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(pipeline = %self.key, shaders = ?self.shaders, "pipeline: not made, the driver's compiler crashed on it before (LARP_WARM_BAD=0: the list is unread)");
            let _ = self.made.set(None);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
            return;
        }
        if let Some(why) = left_out(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            let _ = self.made.set(None);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // Only defer a cached compute pipeline when dispatch is guaranteed to wait.
        // The heartbeat may not yet be installed when the first warm-up workers start.
        static DEFER_COMPUTE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            std::env::var("LARP_DEFER_CACHED_COMPUTE").as_deref() == Ok("1")
        });
        // In resident mode an existing blob must still become a live D3D12
        // object during warmup, including for a quad-mask variant. Graphics
        // pipelines that draws asked for in earlier runs (`drawn-pipelines.txt`)
        // are also kept resident unless opted out or Windows commit headroom is low.
        let compute = self.computes();
        let defer_compute = compute && *DEFER_COMPUTE && HEARTBEAT.load(Ordering::Relaxed) != 0 && waits_for_all();
        let keep_drawn = !compute && keep_drawn_pipeline(&self.key);
        // A quad mask variant is kept once made, under the same commit
        // guard as the drawn ones: the runs list a few hundred
        // (`super::created::note_quad`) and make them while the title is
        // held; released there, each was made again at its first draw, and
        // drawn whole with its base pipeline until then ([`ready`]), which
        // shows (dithered clouds flickering).
        let keep_quad = !compute && keeps_quad_variant(self.base.is_some(), DRAWN_COMMIT_LOW.load(Ordering::Relaxed));
        // One the title created during its world's load (`LARP_KEEP_WORLD_LOAD`)
        // is made and kept too, as if a draw had asked for it, under the same
        // commit guard as the drawn ones and the quad mask variants.
        let world = !compute
            && kept_under_commit_guard(self.world.load(Ordering::Relaxed), DRAWN_COMMIT_LOW.load(Ordering::Relaxed));
        let keep_resident = (compute && !defer_compute) || keep_quad || keep_graphics_pipelines() || keep_drawn || world;
        // With the driver's own cache cold, one drawn in an earlier run is
        // made now too, though its blob is on disk, and released as the
        // others are: the driver keeps what it compiled, so its first draw
        // in play does not wait on that compile ([`warms_driver`]).
        let for_driver = !keep_resident && warms_driver(compute, &self.key);
        // Cycled through the live set ([`cycle`]) once made, or preloaded:
        // either way its blob is held in memory, so that making it again
        // reads no file.
        let cycles = !compute && !world && self.cycles();
        let hold = (cycles || for_driver) && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
        let warming = self.needs_blob_only(keep_resident) && !for_driver;
        // A pipeline made only for its blob, whose blob the warm manifest
        // names and is on disk, is passed over without being described
        // (`super::manifest`): no translation, no root signature.
        let expected = if warming { super::manifest::expected(&self.key) } else { None };
        let decision = super::manifest::warm_decision(
            super::manifest::mode(),
            warming,
            expected.is_some(),
            expected.as_deref().is_some_and(super::blobs::on_disk),
        );
        let skip = decision == super::manifest::Warm::Skip;
        let warmed = super::blobs::holding(hold, || warm_or_make(
            skip,
            || {
                forget_described();
                let (made, passed) = super::blobs::unless_on_disk(warming, host);
                let name = super::blobs::take_last_name();
                let checked = match (decision, expected.as_deref()) {
                    (super::manifest::Warm::Verify, Some(expected)) => {
                        super::manifest::verified(&self.key, expected, name.as_deref())
                    }
                    _ => true,
                };
                if made.is_some() || passed {
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                } else if !checked {
                    super::manifest::forget(&self.key);
                }
                (made, passed)
            },
            || self.release_if_unasked(keep_resident),
            || {
                forget_described();
                let made = host();
                if made.is_some() {
                    let name = super::blobs::take_last_name();
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                }
                made
            },
        ));
        // Passed over and released: only now is it not made.
        let (passed_over, skipped) = passed_over_counted(skip, warmed.is_none());
        if passed_over {
            super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
        }
        if skipped {
            super::manifest::SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
        let Some(made) = warmed else {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
            return;
        };
        if made.is_none() || !self.release_if_unasked(keep_resident) {
            if world && made.is_some() {
                WORLD_LOAD_KEPT.fetch_add(1, Ordering::Relaxed);
            }
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            let prev = kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            if (keep_drawn || keep_quad || world) && made.is_some() && (prev + 1).is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE) {
                refresh_drawn_commit_guard();
            }
            match made {
                Some(made) if cycles => {
                    if self.live.put(Box::new(made), play_frame()) {
                        REMADE.fetch_add(1, Ordering::Relaxed);
                    }
                    went_live(&self.key);
                }
                made => {
                    let _ = self.made.set(made);
                }
            }
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            if for_driver && made.is_some() {
                MADE_FOR_DRIVER.fetch_add(1, Ordering::Relaxed);
            }
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Leaves a disk-warmed pipeline available to be queued by its first
    /// draw. An ask racing the warmup observes this change under QUEUE.
    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        self.warmed.store(true, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    /// Whether it is made (or refused) now: kept, or live ([`Live`]).
    fn is_made(&self) -> bool {
        self.made.get().is_some() || self.live.is_live()
    }

    /// Its host pipeline, if it has one now.
    fn host(&self) -> Option<&HostPipeline> {
        match self.made.get() {
            Some(made) => made.as_ref(),
            None => self.live.get(),
        }
    }

    /// Whether, once made, it goes into the live set ([`cycle`]) rather
    /// than being kept ([`cycles_for`]).
    fn cycles(&self) -> bool {
        cycle_cap().is_some()
            && cycles_for(self.base.is_some(), self.computes(), self.is_mesh(), self.lasting(), amd_host())
    }

    /// Lets go of its host pipeline if it is live, no thread waits for it
    /// and no draw used it since frame `protect_from`: it stands as not
    /// queued and released, as one made for its blob alone, and its next
    /// draw makes it again ([`ready`]). Under the queue's lock, as a first
    /// ask queues it ([`start`]).
    fn let_go(&self, protect_from: u64) -> Option<Box<HostPipeline>> {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        self.live.take_unless_used(protect_from, || {
            self.warmed.store(true, Ordering::Relaxed);
            self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            self.dropped_frame.store(u64::MAX, Ordering::Relaxed);
        })
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && self.asked.load(Ordering::Relaxed) == u64::MAX
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether this pipeline includes a mesh shader stage.
    ///
    /// Mesh PSO creations can take hundreds of milliseconds even on disk-cache hits
    /// (observed p95 419 ms / ~13 frames at 30 FPS on RTX 4080), so they are kept
    /// non-blocking while in flight on later frames once an initial budgeted wait
    /// misses (unless marked `lasting()`).
    fn is_mesh(&self) -> bool {
        self.shaders.iter().any(|s| s.stage == "mesh")
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and a preformatted `GraphicsState::describe()` string.
pub(crate) fn key_of_described<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    described: &str,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(described.as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let described = graphics.map(GraphicsState::describe);
    key_of_described(shaders, described.as_deref().unwrap_or(""))
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match (p.host().is_some(), p.is_made()) {
        (true, _) => None,
        (false, false) => Some("being made".into()),
        (false, true) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

// The resident gameplay run reached about 65 GiB of process private commit.
// Warn about comparable workloads at startup without imposing a hard limit.
const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
/// Stop retaining additional previously-drawn graphics pipelines once Windows
/// commit headroom drops below 4 GiB so 16-32 GiB PCs cannot OOM.
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 64;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static DRAWN_COMMIT_WARNED: AtomicBool = AtomicBool::new(false);

/// Default cap on kept drawn graphics pipelines when `LARP_KEEP_DRAWN_PIPELINES` is unset
/// (KittyGasm default: keeps hot pipelines resident; at 2,343 private RAM and VRAM peaked about 1 GB above the runs held at 1,500, 30-minute run 2026-12-16).
const DEFAULT_KEEP_DRAWN_PIPELINES: usize = 2343;

/// Parses `LARP_KEEP_DRAWN_PIPELINES`:
/// - `0` / `off` / `false` / `no` -> `0` (disabled)
/// - integer >= 2 (e.g. `2343`) -> keep at most the first N drawn pipelines
/// - `1` / `on` / `all` -> `usize::MAX` (all)
/// - unset / empty / `auto` -> [`DEFAULT_KEEP_DRAWN_PIPELINES`] (`2343`)
fn parse_keep_drawn_pipelines_limit(value: Option<&str>) -> usize {
    let Some(v) = value else {
        return DEFAULT_KEEP_DRAWN_PIPELINES;
    };
    let trimmed = v.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return DEFAULT_KEEP_DRAWN_PIPELINES;
    }
    if matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return 0;
    }
    if let Ok(n) = trimmed.parse::<usize>()
        && n >= 2
    {
        return n;
    }
    usize::MAX
}

#[cfg(test)]
fn parse_keep_drawn_pipelines(value: Option<&str>) -> bool {
    parse_keep_drawn_pipelines_limit(value) > 0
}

fn keep_drawn_pipelines_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        // The same reading as the preload run's own check (`preload_asked`),
        // so `LARP_PRELOAD=0 ` (cmd keeps the space) is a normal run here too.
        let preload = preload_asked(std::env::var("LARP_PRELOAD").ok().as_deref());
        if preload {
            0
        } else {
            parse_keep_drawn_pipelines_limit(std::env::var("LARP_KEEP_DRAWN_PIPELINES").ok().as_deref())
        }
    })
}

fn keep_drawn_pipelines_enabled() -> bool {
    keep_drawn_pipelines_limit() > 0
}

fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

fn refresh_drawn_commit_guard() {
    if DRAWN_COMMIT_LOW.load(Ordering::Relaxed) {
        return;
    }
    if let Some(commit) = SystemCommit::sample()
        && drawn_commit_headroom_low(commit.headroom())
    {
        DRAWN_COMMIT_LOW.store(true, Ordering::Relaxed);
        if !DRAWN_COMMIT_WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = commit.headroom() >> 20,
                floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell below 4 GiB; pausing drawn-pipeline and quad mask variant retention to avoid OOM"
            );
        }
    }
}

/// What a start makes of the pipelines whose blobs are on disk,
/// `LARP_PRELOAD_COLD`. Passed over, each is made at its first draw in play:
/// from its file and the driver's cache, or compiled anew when the host
/// driver's own cache is cold (`super::blobs::driver_cache_maybe_cold`),
/// about a second each on AMD's driver ("Preparing shaders" in the world,
/// 2026-12-09). With a warm cache, the 749 drawn ones past the 1,500 kept
/// were passed over at one start (2026-12-16) and each read at its draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColdDriver {
    /// `off`: passed over as when warm.
    Off,
    /// `drawn`, the default: every graphics pipeline drawn in an earlier run
    /// (`drawn-pipelines.txt`, not only the [`keep_drawn_pipelines_limit`]
    /// kept live) is made at the start and released, warm driver cache or
    /// cold: its translation stays in memory, and its blob
    /// (`super::blobs::holding`), so its draw in play reads no file, and the
    /// driver's cache is warm for it.
    Drawn,
    /// `all`: with the driver's cache cold, every one, about 85,000 more (on
    /// the order of an hour on 24 workers): to measure, not to play with.
    All,
}

fn parse_cold_driver(value: Option<&str>) -> ColdDriver {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => ColdDriver::Off,
        Some("all") => ColdDriver::All,
        _ => ColdDriver::Drawn,
    }
}

fn cold_driver_mode() -> ColdDriver {
    static MODE: OnceLock<ColdDriver> = OnceLock::new();
    *MODE.get_or_init(|| parse_cold_driver(std::env::var("LARP_PRELOAD_COLD").ok().as_deref()))
}

/// Whether a pipeline made only for its blob ([`Pending::needs_blob_only`])
/// is made all the same, preloaded ([`ColdDriver`]): a graphics one drawn
/// in an earlier run (or, while the driver's cache may be cold, any, with
/// `all`). Compute pipelines are made at the start anyway.
fn warms_driver(compute: bool, key: &str) -> bool {
    let mode = cold_driver_mode();
    warms_driver_for(mode, compute, || mode == ColdDriver::All && super::blobs::driver_cache_maybe_cold(), || {
        drawn_ever(key)
    })
}

fn warms_driver_for(
    mode: ColdDriver,
    compute: bool,
    maybe_cold: impl FnOnce() -> bool,
    drawn: impl FnOnce() -> bool,
) -> bool {
    !compute
        && match mode {
            ColdDriver::Off => false,
            ColdDriver::All => maybe_cold() || drawn(),
            ColdDriver::Drawn => drawn(),
        }
}

/// Whether draws asked for this graphics pipeline in an earlier run: the
/// whole list, uncapped ([`drawn_before`] is the part kept resident).
fn drawn_ever(key: &str) -> bool {
    static DRAWN: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    DRAWN
        .get_or_init(|| {
            let drawn = super::created::drawn_capped(usize::MAX);
            tracing::info!(
                count = drawn.len(),
                "pipelines: the graphics pipelines drawn in earlier runs are preloaded: made at the start, their \
                 translations and blobs kept in memory (LARP_PRELOAD_COLD=off: not)"
            );
            drawn
        })
        .contains(key)
}

fn drawn_before(key: &str) -> bool {
    static DRAWN: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    DRAWN
        .get_or_init(|| {
            refresh_drawn_commit_guard();
            let limit = keep_drawn_pipelines_limit();
            let drawn = super::created::drawn_capped(limit);
            if limit < usize::MAX {
                tracing::info!(
                    count = drawn.len(),
                    limit,
                    protect_frames = CYCLE_PROTECT_FRAMES,
                    "pipelines: first {limit} drawn graphics pipelines from earlier runs start live, and those drawn cycle through a live set of at most {limit}, down to {} while play needs fewer (LARP_KEEP_DRAWN_PIPELINES=0 to disable)",
                    lowest_cap(limit)
                );
            } else {
                tracing::info!(
                    count = drawn.len(),
                    "pipelines: graphics pipelines draws asked for in earlier runs are kept resident (LARP_KEEP_DRAWN_PIPELINES=0 to disable)"
                );
            }
            drawn
        })
        .contains(key)
}

/// The host pipeline [`Pending::make`] ends with for a pipeline, or `None`
/// if it was passed over for its blob and released ([`Pending::release_if_unasked`]).
///
/// `skip`: the warm manifest passes it over (`super::manifest::Warm::Skip`)
/// without describing it; otherwise `describe` makes it, loads it or passes
/// it over for its blob on disk (`super::blobs::unless_on_disk`), returning
/// what it made and whether it passed it over. Passed over either way, it is
/// released only if nothing asked for it meanwhile: the warming decision was
/// taken before (`Pending::needs_blob_only`), and a draw that asked since
/// then, under the queue's lock, makes `release` refuse, so the pipeline is
/// made here (`host`) rather than left unmade for a draw waiting for it.
fn warm_or_make<T>(
    skip: bool,
    describe: impl FnOnce() -> (Option<T>, bool),
    release: impl FnOnce() -> bool,
    host: impl FnOnce() -> Option<T>,
) -> Option<Option<T>> {
    let (made, passed) = if skip { (None, true) } else { describe() };
    if !passed {
        return Some(made);
    }
    if release() {
        return None;
    }
    Some(host())
}

/// Which counters a pipeline [`warm_or_make`] passed over adds to:
/// `super::blobs::PASSED_OVER`, and `super::manifest::SKIPPED` when the warm
/// manifest passed it over (`skip`). Neither unless it was `released`: one a
/// draw asked for meanwhile is made after all, and is counted as made.
fn passed_over_counted(skip: bool, released: bool) -> (bool, bool) {
    (released, released && skip)
}

/// Forgets what this thread's last description left for the warm manifest
/// (`super::blobs::take_last_name`, `super::samplers::take_run_own`), before
/// [`Pending::make`] describes a pipeline: what it notes is that pipeline's.
fn forget_described() {
    let _ = super::blobs::take_last_name();
    let _ = super::samplers::take_run_own();
}

/// Whether a quad mask variant is kept resident once made: yes, unless the
/// Windows commit headroom fell below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]), which pauses this retention as it does
/// the drawn pipelines'.
fn keeps_quad_variant(is_quad_variant: bool, commit_low: bool) -> bool {
    kept_under_commit_guard(is_quad_variant, commit_low)
}

/// Whether a pipeline `wanted` resident is kept: not while the Windows
/// commit headroom is below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]). The one guard of the quad mask variants
/// ([`keeps_quad_variant`]) and of the world's load (`LARP_KEEP_WORLD_LOAD`,
/// [`world_load_may_mark`]).
fn kept_under_commit_guard(wanted: bool, commit_low: bool) -> bool {
    wanted && !commit_low
}

fn keep_drawn_pipeline(key: &str) -> bool {
    keep_drawn_pipelines_enabled() && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed) && drawn_before(key)
}

/// Where a pipeline that cycles ([`Pending::cycles`]) has its host pipeline
/// while live ([`cycle`]). A draw reads it as it reads a kept one, by a plain
/// load: no lock and no count per draw (with a lock, preparing a frame's
/// 2,800 draws took 0.3 ms more, 2026-12-16). So one let go is not freed at
/// once but laid aside ([`GRAVE`]) until no draw can still hold it.
struct Live<T> {
    /// The host pipeline (a `Box` given up), or null while not live.
    made: AtomicPtr<T>,
    /// Threads asking for it that found it not made ([`ready`]): while any
    /// is, it is not let go, so none waits for one made and let go again.
    asking: AtomicU32,
    /// The last frame a draw asked for it in.
    used: AtomicU64,
    /// It was let go before: its next making is a making again.
    let_go: AtomicBool,
    /// Let go, and no draw has asked for it since ([`note_return`]).
    returned: AtomicBool,
    /// Made ahead of its draws ([`make_followers_ahead`]), none drawing with it yet.
    ahead: AtomicBool,
}

impl<T> Live<T> {
    const fn new() -> Self {
        Self {
            made: AtomicPtr::new(std::ptr::null_mut()),
            asking: AtomicU32::new(0),
            used: AtomicU64::new(0),
            let_go: AtomicBool::new(false),
            returned: AtomicBool::new(false),
            ahead: AtomicBool::new(false),
        }
    }

    fn is_live(&self) -> bool {
        !self.made.load(Ordering::Acquire).is_null()
    }

    /// The host pipeline while live. What is let go is freed only after
    /// [`GRAVE_FRAMES`] frames and [`GRAVE_TIME`] with no thread waiting in
    /// [`ready`] ([`reap`]): a draw holds it for the microseconds it takes.
    fn get(&self) -> Option<&T> {
        // SAFETY: non-null, it points at a `Box` this slot gave up, freed
        // only by [`reap`] long after it was taken out ([`Live::take_unless_used`]).
        unsafe { self.made.load(Ordering::Acquire).as_ref() }
    }

    /// A draw asked for it in `frame` ([`play_frame`]). Written only when it
    /// changes, so the title's threads drawing with it do not contend for
    /// its line. One made ahead and live is counted as drawn with
    /// ([`AHEAD_USED`]); one not live yet is a return ([`note_return`]).
    fn used_in(&self, frame: u64) {
        if self.used.load(Ordering::Relaxed) != frame {
            self.used.store(frame, Ordering::Relaxed);
            if self.ahead.load(Ordering::Relaxed) && self.is_live() && self.ahead.swap(false, Ordering::Relaxed) {
                AHEAD_USED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Puts it live, made in `frame`; whether it had been let go before.
    /// Only the one making it puts it ([`Pending::make`]), once per making.
    fn put(&self, made: Box<T>, frame: u64) -> bool {
        self.used.store(frame, Ordering::Relaxed);
        let old = self.made.swap(Box::into_raw(made), Ordering::AcqRel);
        debug_assert!(old.is_null(), "a live pipeline made again");
        self.let_go.load(Ordering::Relaxed)
    }

    fn ask(&self) -> Asking<'_> {
        self.asking.fetch_add(1, Ordering::SeqCst);
        IN_READY.fetch_add(1, Ordering::SeqCst);
        Asking(&self.asking)
    }

    /// Takes it out of the live set, running `then` first, unless a thread
    /// asks for it ([`Live::ask`]) or a draw used it since frame
    /// `protect_from`. What it returns must outlive every draw that may hold
    /// it: [`GRAVE`]. Called with the queue's lock held ([`Pending::let_go`]),
    /// so never twice at once.
    fn take_unless_used(&self, protect_from: u64, then: impl FnOnce()) -> Option<Box<T>> {
        if self.asking.load(Ordering::SeqCst) != 0 || self.used.load(Ordering::Relaxed) >= protect_from || !self.is_live() {
            return None;
        }
        then();
        self.let_go.store(true, Ordering::Relaxed);
        self.returned.store(true, Ordering::Relaxed);
        if self.ahead.swap(false, Ordering::Relaxed) {
            AHEAD_UNUSED.fetch_add(1, Ordering::Relaxed);
        }
        let made = self.made.swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: non-null, a `Box` given up by [`Live::put`], now out of the slot.
        (!made.is_null()).then(|| unsafe { Box::from_raw(made) })
    }
}

impl<T> Drop for Live<T> {
    fn drop(&mut self) {
        let made = *self.made.get_mut();
        if !made.is_null() {
            // SAFETY: a `Box` given up by [`Live::put`]; nothing can read it now.
            drop(unsafe { Box::from_raw(made) });
        }
    }
}

/// A thread asking for a pipeline that cycles ([`Live::ask`]).
struct Asking<'a>(&'a AtomicU32);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
        IN_READY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Threads in [`ready`]'s slow path: making a pipeline or waiting for one,
/// possibly holding another a draw got before ([`crate::draw`]'s quad mask
/// variant is asked for with its base held). Nothing laid aside is freed
/// meanwhile ([`reap`]).
static IN_READY: AtomicU64 = AtomicU64::new(0);

/// Host pipelines let go ([`cycle`]), with the frame and time they were, until
/// [`reap`] frees them.
static GRAVE: Mutex<VecDeque<(u64, Instant, Dead)>> = Mutex::new(VecDeque::new());

/// A host pipeline let go, to be freed on the progress thread.
struct Dead(#[allow(dead_code)] Box<HostPipeline>);

// SAFETY: D3D12 objects are free-threaded (as for `Pending`); the rest of a
// host pipeline is plain data, only read.
unsafe impl Send for Dead {}

/// Frames and time a host pipeline let go is kept before it is freed: a draw
/// that read it before holds it microseconds, and a list that bound it holds
/// its D3D12 objects itself (`crate::draw::State::bind`).
const GRAVE_FRAMES: u64 = 600;
const GRAVE_TIME: Duration = Duration::from_secs(10);

/// Whether one let go in frame `at_frame`, `waited` ago, may be freed now in
/// `frame`, with `in_ready` threads in [`ready`]'s slow path.
fn may_free(at_frame: u64, waited: Duration, frame: u64, in_ready: u64) -> bool {
    in_ready == 0 && frame.saturating_sub(at_frame) >= GRAVE_FRAMES && waited >= GRAVE_TIME
}

/// Frees the host pipelines let go long enough ago ([`may_free`]).
fn reap(frame: u64) {
    let mut freed = Vec::new();
    {
        let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
        while let Some((at, when, _)) = grave.front() {
            if !may_free(*at, when.elapsed(), frame, IN_READY.load(Ordering::SeqCst)) {
                break;
            }
            freed.extend(grave.pop_front().map(|(_, _, dead)| dead));
        }
    }
    drop(freed);
}

/// Whether a pipeline cycles through the live set ([`cycle`]) when it is
/// capped: a graphics pipeline, unless it is a quad mask variant (let go,
/// one drawn whole until made again showed: dithered clouds flickering) or
/// one whose loss lasts. A mesh pipeline cycles only on AMD: on NVIDIA one
/// took 419 ms at p95 to make again from its blob (missing for those
/// frames), and most of this title's drawn pipelines are mesh pipelines,
/// so left out on AMD too the cap covered 502 of them (2026-12-16).
fn cycles_for(quad_variant: bool, compute: bool, mesh: bool, lasting: bool, amd: bool) -> bool {
    !quad_variant && !compute && !lasting && (!mesh || amd)
}

/// The most graphics pipelines live in the cycled set
/// (`LARP_KEEP_DRAWN_PIPELINES=<N>`, [`DEFAULT_KEEP_DRAWN_PIPELINES`]):
/// `None` when they are not cycled (`0`: none kept; `1`/`all`: every one
/// kept; `LARP_KEEP_GRAPHICS_PIPELINES`; a preload run).
fn cycle_cap() -> Option<usize> {
    let limit = keep_drawn_pipelines_limit();
    (limit > 0 && limit < usize::MAX && !keep_graphics_pipelines()).then_some(limit)
}

/// Frames of play ([`play_frame`]) a pipeline a draw used stays live in,
/// however many are ([`cycle`]): about 30 s at 60 frames a second. A scene drawing with more
/// than the cap keeps them all; only those it left go. At 300 frames (5 s)
/// two in three let go were made again within the same 19-minute run
/// (3,020 let go, 1,978 made again, 2026-12-16): the places just left.
const CYCLE_PROTECT_FRAMES: u64 = 1_800;

/// The cycled pipelines live now ([`went_live`]), and how many.
static LIVE: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());
static LIVE_COUNT: AtomicU64 = AtomicU64::new(0);
/// Let go from the live set ([`cycle`]), and made again after.
static LET_GO: AtomicU64 = AtomicU64::new(0);
static REMADE: AtomicU64 = AtomicU64::new(0);

/// The pipeline with `key` went live ([`Pending::make`]). One the title's
/// creations never named (not in [`SHARED`]) is not cycled: it stays live.
fn went_live(key: &str) {
    let p = SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.get(key).cloned());
    if let Some(p) = p {
        {
            let mut by_id = BY_ID.lock().unwrap_or_else(|e| e.into_inner());
            by_id.get_or_insert_with(HashMap::new).entry(super::follow::key_id(key)).or_insert_with(|| p.clone());
        }
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.push(p);
        LIVE_COUNT.store(live.len() as u64, Ordering::Relaxed);
    }
}

/// Keeps the live set at `cap` ([`victims`]), in frame `frame` and frame of
/// play `play` ([`play_frame`]): lets go of
/// those draws used least lately, down to a 32nd below `cap` so that this
/// runs once per some dozens made, not at each. What is let go is laid aside
/// ([`GRAVE`]) and freed later here ([`reap`]), on the progress thread, not on
/// a title thread.
fn cycle(cap: usize, frame: u64, play: u64) {
    reap(frame);
    if LIVE_COUNT.load(Ordering::Relaxed) as usize <= cap {
        return;
    }
    let protect_from = play.saturating_sub(CYCLE_PROTECT_FRAMES);
    let mut gone = Vec::new();
    let left = {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let used: Vec<u64> = live.iter().map(|p| p.live.used.load(Ordering::Relaxed)).collect();
        let mut out = vec![false; live.len()];
        for i in victims(&used, cap, protect_from) {
            if let Some(made) = live[i].let_go(protect_from) {
                gone.push(made);
                out[i] = true;
            }
        }
        if !gone.is_empty() {
            let mut i = 0;
            live.retain(|_| {
                i += 1;
                !out[i - 1]
            });
            LIVE_COUNT.store(live.len() as u64, Ordering::Relaxed);
        }
        live.len()
    };
    let n = gone.len() as u64;
    if n == 0 {
        return;
    }
    {
        let now = Instant::now();
        let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
        grave.extend(gone.into_iter().map(|made| (frame, now, Dead(made))));
    }
    let total = LET_GO.fetch_add(n, Ordering::Relaxed) + n;
    static SAID: Mutex<Option<Instant>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_none_or(|at| at.elapsed() >= Duration::from_secs(30)) {
        *said = Some(Instant::now());
        let (blobs_in_memory, blob_bytes, made_from_memory) = super::blobs::held_counts();
        tracing::info!(
            live = left,
            cap,
            let_go_now = n,
            let_go = total,
            made_again = REMADE.load(Ordering::Relaxed),
            drawn_again = RETURNS.load(Ordering::Relaxed),
            made_ahead = AHEAD.load(Ordering::Relaxed),
            made_ahead_drawn = AHEAD_USED.load(Ordering::Relaxed),
            made_ahead_unused = AHEAD_UNUSED.load(Ordering::Relaxed),
            blobs_in_memory,
            blobs_in_memory_mib = format_args!("{:.1}", blob_bytes as f64 / 1048576.0),
            made_from_memory,
            frame,
            play_frame = play,
            "pipelines: graphics pipelines cycled out of the live set, those no draw used for longest (said every 30 s at most)"
        );
    }
}

/// Which of the live pipelines, last used in the frames `used`, to let go
/// to keep at most `cap` live: none while `cap` or fewer are, else down to
/// a 32nd below it, those used least lately first, none used since
/// `protect_from` ([`CYCLE_PROTECT_FRAMES`]).
fn victims(used: &[u64], cap: usize, protect_from: u64) -> Vec<usize> {
    if used.len() <= cap {
        return Vec::new();
    }
    let need = used.len() - (cap - cap / 32);
    let mut old: Vec<usize> = (0..used.len()).filter(|&i| used[i] < protect_from).collect();
    old.sort_by_key(|&i| used[i]);
    old.truncate(need);
    old
}

/// Frames of play: frames that drew as play does ([`PlayClock`]). A
/// pipeline's last use and its protection ([`CYCLE_PROTECT_FRAMES`]) count
/// these, so on a pause menu nothing ages and nothing is let go, to be
/// made again all at once on the way back (2026-12-16: a pause let go of
/// the scene's pipelines, made again at its end).
static PLAY_FRAME: AtomicU64 = AtomicU64::new(0);

fn play_frame() -> u64 {
    PLAY_FRAME.load(Ordering::Relaxed)
}

/// Draws a frame of play has at least. A pause menu drew 10 to 81 a frame,
/// play 500 to 12,750 (mostly 5,000 to 10,000; 19 minutes, 2026-12-16).
const PLAY_LEAST_DRAWS: u64 = 128;

/// Whether frames that drew `per_frame` each are play, against `usual`,
/// those of recent play: a sixteenth of it, [`PLAY_LEAST_DRAWS`] at least.
fn plays(per_frame: u64, usual: u64) -> bool {
    per_frame >= (usual / 16).max(PLAY_LEAST_DRAWS)
}

/// Counts frames of play ([`PLAY_FRAME`]) on the progress thread.
#[derive(Default)]
struct PlayClock {
    frame: u64,
    drawn: u64,
    /// Draws per frame of recent play.
    usual: u64,
}

impl PlayClock {
    /// In frame `frame`, with `drawn` draws so far: the frame of play now.
    fn tick(&mut self, frame: u64, drawn: u64) -> u64 {
        let frames = frame.saturating_sub(self.frame);
        let draws = drawn.saturating_sub(self.drawn);
        (self.frame, self.drawn) = (frame, drawn);
        if frames == 0 {
            return play_frame();
        }
        let per_frame = draws / frames;
        if !plays(per_frame, self.usual) {
            return play_frame();
        }
        self.usual = if self.usual == 0 { per_frame } else { self.usual - self.usual / 8 + per_frame / 8 };
        PLAY_FRAME.fetch_add(frames, Ordering::Relaxed) + frames
    }
}

/// Drawn again after being let go: asked for by a draw while not live
/// ([`note_return`]).
static RETURNS: AtomicU64 = AtomicU64::new(0);
/// Made ahead of their draws ([`make_followers_ahead`]), and of those, drawn
/// with and let go unused.
static AHEAD: AtomicU64 = AtomicU64::new(0);
static AHEAD_USED: AtomicU64 = AtomicU64::new(0);
static AHEAD_UNUSED: AtomicU64 = AtomicU64::new(0);
/// The cycled pipelines by their keys' [`super::follow::key_id`], for those made ahead.
static BY_ID: Mutex<Option<HashMap<u64, Arc<Pending>>>> = Mutex::new(None);
/// Which come back together ([`super::follow`]); `None` until read.
static LINKS: Mutex<Option<super::follow::Links>> = Mutex::new(None);
/// Returns not yet learnt from ([`Learner`]), with when they came.
static SEEN: Mutex<Vec<(u64, Instant)>> = Mutex::new(Vec::new());

/// A draw asked for `p`, let go before ([`ready`]): learnt from on the
/// progress thread ([`Learner`]), and those that came back after it before
/// are made now, ahead of their draws.
fn note_return(p: &Pending) {
    RETURNS.fetch_add(1, Ordering::Relaxed);
    // Asked for before it was made ahead: a return.
    p.live.ahead.store(false, Ordering::Relaxed);
    let id = super::follow::key_id(&p.key);
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).push((id, Instant::now()));
    make_followers_ahead(id);
}

/// Queues for the workers those that came back after the pipeline `id`
/// ([`super::follow::Links::followers`]) and are let go now. A title
/// thread never waits here for the links.
fn make_followers_ahead(id: u64) {
    if !workers() {
        return;
    }
    let ids = match LINKS.try_lock() {
        Ok(links) => links.as_ref().map(|l| l.followers(id)).unwrap_or_default(),
        Err(_) => return,
    };
    if ids.is_empty() {
        return;
    }
    let followers: Vec<Arc<Pending>> = {
        let by_id = BY_ID.lock().unwrap_or_else(|e| e.into_inner());
        let Some(by_id) = by_id.as_ref() else { return };
        ids.iter().filter_map(|i| by_id.get(i).cloned()).collect()
    };
    for f in followers {
        if f.live.let_go.load(Ordering::Relaxed)
            && !f.is_made()
            && f.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
        {
            f.live.ahead.store(true, Ordering::Relaxed);
            AHEAD.fetch_add(1, Ordering::Relaxed);
            start(&f, QUEUED);
        }
    }
}

/// Learns from the returns ([`SEEN`]) on the progress thread, reading the
/// links of earlier runs first, and saves them every [`Learner::EVERY`].
#[derive(Default)]
struct Learner {
    saved: Option<Instant>,
}

impl Learner {
    const EVERY: Duration = Duration::from_secs(120);

    fn tick(&mut self) {
        // Not before the cache's folder is known: the links of earlier runs are there.
        let Some(dir) = super::blobs::dir() else { return };
        let seen = std::mem::take(&mut *SEEN.lock().unwrap_or_else(|e| e.into_inner()));
        let mut guard = LINKS.lock().unwrap_or_else(|e| e.into_inner());
        let links = guard.get_or_insert_with(|| {
            let links = super::follow::Links::load(dir);
            tracing::info!(pipelines_with_followers = links.leaders(), "pipelines: which cycled pipelines come back together, as earlier runs learnt ({})", super::follow::FILE);
            links
        });
        for (id, at) in seen {
            links.saw(id, at);
        }
        let saved = *self.saved.get_or_insert_with(Instant::now);
        if saved.elapsed() < Self::EVERY || !links.take_changed() {
            return;
        }
        self.saved = Some(Instant::now());
        let text = links.to_text();
        drop(guard);
        if let Err(e) = super::follow::save(dir, &text) {
            tracing::warn!(error = %e, "pipelines: could not save {}", super::follow::FILE);
        }
    }
}

/// The live set's cap now ([`Adapt`]), for its log lines.
static CAP_NOW: AtomicUsize = AtomicUsize::new(0);
/// Frames of play between looks at the cap: a minute at 60 a second.
const ADAPT_FRAMES: u64 = 3_600;
/// Frames of play a pipeline counts as in use after its last draw, for the
/// cap's going down ([`next_cap`]): two minutes at 60 a second.
const ACTIVE_FRAMES: u64 = 7_200;

/// Moves the live set's cap with what play needs ([`next_cap`]), at most
/// `LARP_KEEP_DRAWN_PIPELINES` (the ceiling) and down to half of it.
#[derive(Default)]
struct Adapt {
    cap: usize,
    from: u64,
    let_go: u64,
    back: u64,
    calm: u32,
}

impl Adapt {
    fn tick(&mut self, ceiling: usize, play: u64) -> usize {
        let low = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
        if self.cap == 0 {
            self.cap = ceiling;
            self.from = play;
            (self.let_go, self.back) = adapt_counts();
        }
        if low && self.cap != lowest_cap(ceiling) {
            tracing::warn!(cap = lowest_cap(ceiling), was = self.cap, "pipelines: live set cap down to its lowest, Windows commit is low");
            self.cap = lowest_cap(ceiling);
        }
        if play.saturating_sub(self.from) >= ADAPT_FRAMES {
            let (let_go, back) = adapt_counts();
            let (gone, came_back) = (let_go - self.let_go, back - self.back);
            let since = play.saturating_sub(ACTIVE_FRAMES);
            let (live, active) = {
                let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                (live.len(), live.iter().filter(|p| p.live.used.load(Ordering::Relaxed) >= since).count())
            };
            let was = self.cap;
            self.cap = next_cap(was, ceiling, gone, came_back, active, &mut self.calm, low);
            tracing::info!(
                cap = self.cap,
                was,
                ceiling,
                live,
                in_use = active,
                let_go = gone,
                came_back,
                made_ahead = AHEAD.load(Ordering::Relaxed),
                made_ahead_drawn = AHEAD_USED.load(Ordering::Relaxed),
                made_ahead_unused = AHEAD_UNUSED.load(Ordering::Relaxed),
                pipelines_with_followers = LINKS.try_lock().ok().and_then(|l| l.as_ref().map(|l| l.leaders())).unwrap_or(0),
                "pipelines: live set over the last minute of play (cap at most LARP_KEEP_DRAWN_PIPELINES, lower while play needs fewer)"
            );
            self.from = play;
            (self.let_go, self.back) = (let_go, back);
        }
        CAP_NOW.store(self.cap, Ordering::Relaxed);
        self.cap
    }
}

/// Let go so far, and come back so far: drawn again after being let go, or
/// made ahead and drawn with (it would have come back).
fn adapt_counts() -> (u64, u64) {
    (
        LET_GO.load(Ordering::Relaxed),
        RETURNS.load(Ordering::Relaxed) + AHEAD_USED.load(Ordering::Relaxed),
    )
}

/// The lowest the live set's cap goes ([`next_cap`]): half its ceiling.
fn lowest_cap(ceiling: usize) -> usize {
    (ceiling / 2).max(1)
}

/// The live set's next cap after a minute of play in which `gone` were let
/// go and `back` came back, with `active` drawn in the last
/// [`ACTIVE_FRAMES`]. The cap is there to save memory, so it never goes
/// above `ceiling` (`LARP_KEEP_DRAWN_PIPELINES`): raised over it to 2,343,
/// fewer came back but the process took about 1 GB more RAM and VRAM at
/// peak (12.5 GB each, 2026-12-16). A tenth less (down to [`lowest_cap`])
/// after two calm minutes, few back and under 60% of it in use, so never
/// below what is in use; a quarter more (64 at least, up to `ceiling`) when
/// half or more came back; the lowest while Windows commit is `low`.
fn next_cap(cap: usize, ceiling: usize, gone: u64, back: u64, active: usize, calm: &mut u32, low: bool) -> usize {
    let lowest = lowest_cap(ceiling);
    if low {
        *calm = 0;
        return lowest;
    }
    if gone >= 32 && back * 2 >= gone {
        *calm = 0;
        return (cap + (cap / 4).max(64)).min(ceiling);
    }
    if back * 8 <= gone && active * 10 < cap * 6 {
        *calm += 1;
        if *calm >= 2 {
            *calm = 0;
            return (cap - cap / 10).max(lowest);
        }
        return cap;
    }
    *calm = 0;
    cap
}

/// Sets the startup policy before any host pipelines are created.
pub fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(keep_graphics_pipelines = keep, "pipelines: graphics pipeline residency");
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

struct SystemCommit {
    used: u64,
    limit: u64,
}

impl SystemCommit {
    fn sample() -> Option<Self> {
        use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
        let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
        let mut info = PERFORMANCE_INFORMATION {
            cb: size,
            ..Default::default()
        };
        // SAFETY: the buffer and its size describe a writable PERFORMANCE_INFORMATION.
        if unsafe { K32GetPerformanceInfo(&mut info, size) } == 0 || info.PageSize == 0 || info.CommitLimit == 0 {
            return None;
        }
        Some(Self {
            used: (info.CommitTotal as u64).saturating_mul(info.PageSize as u64),
            limit: (info.CommitLimit as u64).saturating_mul(info.PageSize as u64),
        })
    }

    fn headroom(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let headroom_mib = self.headroom() >> 20;
        if self.headroom() < threshold {
            tracing::warn!(
                phase, used_mib, limit_mib, headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(phase, used_mib, limit_mib, headroom_mib, "resident graphics pipelines: Windows system commit");
        }
    }
}

/// Graphics pipelines kept for draws, including those retained at warmup, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
/// Of [`RELEASED`], those preloaded ([`warms_driver`]): their blobs were on
/// disk.
static MADE_FOR_DRIVER: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Non-blocking peek of `p`'s host pipeline: returns `Some` only if already
/// made, without queuing, waiting, or updating drop state.
pub(crate) fn peek(p: &Pending) -> Option<&HostPipeline> {
    p.host()
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    p.live.used_in(play_frame());
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
        if !p.computes() {
            // The next start keeps it resident once made ([`drawn_before`]).
            super::created::note_drawn(&p.key);
        }
    }
    if let Some(made) = p.host() {
        return Some(made);
    }
    // Asking: not let go meanwhile once made ([`Live::take_unless_used`]).
    let _asking = p.live.ask();
    if !p.is_made() {
        if p.live.returned.load(Ordering::Relaxed) && p.live.returned.swap(false, Ordering::Relaxed) {
            note_return(p);
        }
        start(p, REQUESTED);
        // When worker spawning failed (`!workers()`), `start` already built `p`
        // synchronously; re-check before applying any budget/wait path.
        if !p.is_made() {
            match run_budgeted_wait(
                p.lasting(),
                p.base.is_some(),
                p.is_mesh(),
                &p.dropped_frame,
                frame,
                pipeline_wait_budget(),
                |budget| wait_budgeted(p, frame, budget),
                || p.is_made(),
            ) {
                BudgetedWait::SkipQuadVariant => {
                    // `quad_mask` variant: `draw::State::quad_pipeline` seamlessly falls
                    // back to the already-compiled `base` pipeline while workers compile
                    // this variant in the background. Spend 0 ms of the frame's wait
                    // budget so normal pipelines keep the full budget.
                }
                BudgetedWait::SkipInFlight => {
                    // Already queued and dropped earlier: return `None` immediately (0 us)
                    // without burning another wait-budget slice or escalating into `wait_for`
                    // / inline `claim()` while a background worker finishes the PSO.
                }
                BudgetedWait::Wait(_) => {
                    // `run_budgeted_wait` already ran `wait_budgeted` and recorded
                    // `dropped_frame` if `p.made` is still empty.
                }
                BudgetedWait::DefaultPath => {
                    if waits_for_all() {
                        wait_for(p, frame);
                    } else {
                        wait(p, frame);
                        if !p.is_made() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                            wait_lasting(p, frame);
                        }
                    }
                }
            }
        }
    }
    p.host()
}

/// Whether a previous-run cache may finish warming after the title starts.
/// The cold first run keeps its existing full-wait behavior.
fn skip_cached_startup_wait() -> bool {
    static SKIP: OnceLock<bool> = OnceLock::new();
    *SKIP.get_or_init(|| {
        let skip = std::env::var("LARP_PIPELINE_STARTUP_WAIT")
            .ok()
            .is_some_and(|value| parse_startup_wait_disabled(Some(&value)));
        if skip {
            tracing::info!(
                "pipelines: cached startup wait is disabled (LARP_PIPELINE_STARTUP_WAIT=0)"
            );
        }
        skip
    })
}

fn parse_startup_wait_disabled(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn should_skip_cached_startup_wait(enabled: bool, listed_queued: bool, listed_count: u64) -> bool {
    enabled && listed_queued && listed_count > 0
}

/// Publishes the final listed count before readers observe the queue as complete.
fn publish_listed_queue(listed_count: u64, count: &AtomicU64, queued: &AtomicBool) {
    count.store(listed_count, Ordering::Relaxed);
    queued.store(true, Ordering::Release);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    SkipInFlight,
    Wait(Duration),
    DefaultPath,
}

/// Wait policy when `LARP_PIPELINE_WAIT_MS` is configured.
///
/// - Unset/zero budget or `lasting` pipelines (compute + `BAKE_PIXEL_SHADERS`)
///   always use `DefaultPath`.
/// - Non-lasting `quad_mask` variants skip the budget immediately (#1277)
///   because `draw::State::quad_pipeline` falls back to the base pipeline.
/// - First miss (`dropped_frame == u64::MAX`) spends up to `budget` so fast
///   PSOs still complete in-frame with zero pop-in.
/// - Same-frame repeats (`frame <= dropped_frame`, also guarding a 1-frame
///   stale read across `ORIGIN`) and cross-frame retries of in-flight mesh
///   pipelines (`is_mesh`) take `SkipInFlight` at 0 us while background
///   workers finish `p.make()`.
/// - Later frames (`frame > dropped_frame`) of non-mesh graphics pipelines
///   fall back to `DefaultPath` to preserve Issue #335 protection for
///   one-shot VS+PS passes (shadows, lighting, decals, PostFX).
fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    is_mesh: bool,
    dropped_frame: u64,
    frame: u64,
    budget: Option<Duration>,
) -> BudgetedWait {
    match budget {
        Some(_) if !lasting && is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(d) if !lasting && dropped_frame == u64::MAX => BudgetedWait::Wait(d),
        Some(_) if !lasting && (frame <= dropped_frame || is_mesh) => BudgetedWait::SkipInFlight,
        _ => BudgetedWait::DefaultPath,
    }
}

/// Records the earliest frame in which a pipeline missed its budgeted wait.
/// Uses `fetch_min` against the `u64::MAX` sentinel so out-of-order concurrent
/// misses across an `ORIGIN` boundary converge monotonically to the minimum
/// missed frame, ensuring same-frame repeats (and cross-frame mesh retries)
/// take `SkipInFlight` while later-frame non-mesh graphics still fall back to
/// `DefaultPath` (#335).
fn record_budget_miss(dropped_frame: &AtomicU64, frame: u64) {
    dropped_frame.fetch_min(frame, Ordering::AcqRel);
}

/// Evaluates [`budgeted_wait`] against a pipeline's `dropped_frame` atomic,
/// invokes `wait_fn` on `BudgetedWait::Wait`, and records the miss via
/// [`record_budget_miss`] if `is_ready()` is still false afterward.
fn run_budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    is_mesh: bool,
    dropped_frame: &AtomicU64,
    frame: u64,
    budget: Option<Duration>,
    wait_fn: impl FnOnce(Duration),
    is_ready: impl FnOnce() -> bool,
) -> BudgetedWait {
    // Upstream (v1.2.1): a quad mask variant never blocks its draw unless
    // `LARP_QUAD_VARIANT_WAIT=1` asks for it; it is drawn whole with its base
    // pipeline until the workers have made it.
    if !lasting && is_quad_variant && !quad_variant_waits() {
        return BudgetedWait::SkipQuadVariant;
    }
    let action = budgeted_wait(
        lasting,
        is_quad_variant,
        is_mesh,
        dropped_frame.load(Ordering::Acquire),
        frame,
        budget,
    );
    if let BudgetedWait::Wait(d) = action {
        wait_fn(d);
        if !is_ready() {
            record_budget_miss(dropped_frame, frame);
        }
    }
    action
}

/// Whether a draw waits for its quad mask variant (`Pending::quad_of`)
/// being made, `LARP_QUAD_VARIANT_WAIT=1` (the earlier behaviour). By
/// default it does not: a variant not made yet is made on the thread that
/// waits for it, the title's, a graphics compile of up to 2.7 s in one run
/// at sea with the whole frame held. Drawn with its base pipeline meanwhile,
/// the draw covers the pixels the mask would leave out, for the frames until
/// the workers have made the variant.
fn quad_variant_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_QUAD_VARIANT_WAIT").as_deref() == Ok("1");
        if on {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (LARP_QUAD_VARIANT_WAIT)");
        }
        on
    })
}

/// Default per-frame pipeline compile wait budget in milliseconds when `LARP_PIPELINE_WAIT_MS`
/// is unset (KittyGasm AMD default: 8 ms prevents cold/warm driver stalls; `0`/`off` disables).
const DEFAULT_PIPELINE_WAIT_MS: u64 = 8;

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let Some(v) = raw else {
        return Some(Duration::from_millis(DEFAULT_PIPELINE_WAIT_MS));
    };
    let trimmed = v.trim();
    if trimmed.is_empty() {
        return Some(Duration::from_millis(DEFAULT_PIPELINE_WAIT_MS));
    }
    if matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    let ms = trimmed.parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// Opt-in per-frame wait budget (`LARP_PIPELINE_WAIT_MS=<ms>`) for
/// non-lasting graphics pipelines. After an initial budgeted wait misses,
/// non-lasting mesh pipelines stay `SkipInFlight` across frames while
/// background workers complete them, whereas non-mesh graphics pipelines
/// still escalate to `DefaultPath` / `wait_for` on subsequent frames (#335).
/// Unset or 0 keeps the default wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let budget = parse_wait_budget(std::env::var("LARP_PIPELINE_WAIT_MS").ok().as_deref());
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use opt-in per-frame wait budget (LARP_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`LARP_D3D12_GBV` with the debug layer; [`crate::host::d3d12_gbv_on`]). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    crate::host::d3d12_gbv_on()
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Every microsecond a title thread spent in a pipeline wait scope, sampled
/// or not, including time in a compile past the frame's budget. Sequential
/// waits for one draw add up; the scopes do not nest.
static BLOCKED_US: AtomicU64 = AtomicU64::new(0);

/// [`BLOCKED_US`] in ms, for the log.
fn blocked_ms() -> f64 {
    BLOCKED_US.load(Ordering::Relaxed) as f64 / 1e3
}

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        // A worker took it ([`claim`] saw it taken, and [`Queue::pop`] set
        // its maker under the same lock): it runs below normal, this thread
        // does not, so it is raised for as long as it makes it.
        boost_maker(p);
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while !p.is_made() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    BLOCKED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            let (from_blob, compiled) = super::blobs::in_play_counts();
            tracing::info!(
                ms = waited.as_millis() as u64,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                frame,
                pso = %p.key(),
                quad = p.base.is_some(),
                base_pso = p.base.as_ref().map(|base| base.key()),
                created_in_play = from_blob.n + compiled.n,
                created_in_play_from_blob = from_blob.n,
                from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
                from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
                created_in_play_compiled = compiled.n,
                compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
                compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
                blocked_ms_total = format_args!("{:.3}", blocked_ms()),
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (WAITING.load(Ordering::Relaxed) != 0
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    // SAFETY: the heartbeat of this build of the title
                    // (`larp_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
///
/// Its creation is counted towards the in-play split
/// ([`super::blobs::in_play`]).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    super::blobs::in_play(|| p.make());
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished();
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `larp-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.is_made();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed. At each wake the worker
/// making it, once one has taken it, is raised to normal priority
/// ([`boost_maker`]), outside `DONE`'s lock; `made` is looked at under the
/// lock before each wait, and set before the lock is taken to notify, so no
/// notification is missed. A pipeline still queued when the wait begins has
/// no maker to raise, and the next wake may be its own completion: the
/// worker that takes it raises itself then, the ask being made before
/// ([`boost_on_pop`]).
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = &DONE;
    loop {
        boost_maker(p);
        let held = lock.lock().unwrap_or_else(|e| e.into_inner());
        if p.is_made() {
            break;
        }
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        let _ = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner());
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`LARP_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it,
    // unless the title created it during its world's load: a blob on disk
    // is not a live pipeline, so that one is made and kept now.
    if queue_skips_warmed(p.warmed.load(Ordering::Relaxed), p.world.load(Ordering::Relaxed)) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// Whether [`queue`] leaves a pipeline to its first draw: one warmed from
/// its blob and released, unless it is kept for the world's load.
fn queue_skips_warmed(warmed: bool, world: bool) -> bool {
    warmed && !world
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    // The world's load (after the menu's hold, before the render phases):
    // kept once made (`LARP_KEEP_WORLD_LOAD=1`, opt-in). Otherwise these
    // are made and let go with nothing asking, and the world's first frames
    // make them again at their draws (139 in the first second of one run, a
    // 1.6 s frame).
    if keep_world_load()
        && !p.computes()
        && in_world_load(
            PHASES_HOOKED.load(Ordering::Relaxed),
            HOLD.load(Ordering::Relaxed),
            PHASES_DONE.load(Ordering::Relaxed),
            HOLD_ENDED_MS.load(Ordering::Relaxed),
            crate::host::now_ms(),
        )
        && world_load_admits(&p)
    {
        p.world.store(true, Ordering::Relaxed);
    }
    queue(&p);
    // `LARP_QUAD_PREWARM`: a creation before the render phases (the menu's
    // set, the world's load) has its quad mask variant queued with it, so
    // that the hold and the load make both, and keep it (`keeps_quad_variant`,
    // under the commit guard). Without it, on a start with no list of
    // variants (a new install) each variant's first draw finds none: drawn
    // whole with its base pipeline until the workers have made it
    // (`BudgetedWait::SkipQuadVariant`, the dithered fade-in flickering), or
    // made on the draw thread with `LARP_QUAD_VARIANT_WAIT=1`. `shared` and
    // the queue hand back the one already queued or made, so a variant is
    // never queued twice.
    if quad_prewarm()
        && !PHASES_DONE.load(Ordering::Relaxed)
        && let Some(g) = p.graphics.as_deref()
        && g.takes_quad_mask()
    {
        let q = shared(Pending::quad_of(&p));
        if !q.is_made() {
            queue(&q);
            QUAD_AT_CREATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    p
}

/// Pipelines made and kept because the title created them during its
/// world's load ([`Pending::world`]).
static WORLD_LOAD_KEPT: AtomicU64 = AtomicU64::new(0);

/// The most creations the world's load marks to keep: the world's first
/// second made 139 at their draws in one run, so this covers the entry burst
/// while bounding what an 8-12 GB card or a 16-32 GB PC holds extra.
const WORLD_LOAD_MAX: u64 = 256;

/// Creations the world's load has marked ([`world_load_admits`]).
static WORLD_LOAD_MARKED: AtomicU64 = AtomicU64::new(0);

/// Whether one more creation in the world's load may be marked to keep: not
/// past [`WORLD_LOAD_MAX`], and not once Windows commit headroom is low (the
/// same 4 GiB floor that pauses drawn-pipeline retention).
fn world_load_admits(p: &Pending) -> bool {
    if p.world.load(Ordering::Relaxed) {
        return true;
    }
    let marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed);
    if marked.is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE) {
        refresh_drawn_commit_guard();
    }
    if !world_load_may_mark(marked, DRAWN_COMMIT_LOW.load(Ordering::Relaxed)) {
        return false;
    }
    WORLD_LOAD_MARKED.fetch_add(1, Ordering::Relaxed) < WORLD_LOAD_MAX
}

/// [`world_load_admits`] for `marked` creations so far and the commit guard.
fn world_load_may_mark(marked: u64, commit_low: bool) -> bool {
    kept_under_commit_guard(marked < WORLD_LOAD_MAX, commit_low)
}

/// Whether `LARP_KEEP_WORLD_LOAD` keeps the pipelines made for the world's
/// load: opt-in, only when it is `1`.
fn parse_keep_world_load(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn keep_world_load() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_keep_world_load(std::env::var("LARP_KEEP_WORLD_LOAD").ok().as_deref()))
}

/// The detour of the title's render-phase build is placed
/// ([`render_phases_hooked`]): only then does [`wait_until_all_made`] run,
/// so only then can [`PHASES_DONE`] close the world-load window.
static PHASES_HOOKED: AtomicBool = AtomicBool::new(false);

/// When (host ms) the menu's hold ended; 0 while it has not.
static HOLD_ENDED_MS: AtomicU64 = AtomicU64::new(0);

/// The longest the world-load window stays open after the hold, in case the
/// render phases are never built (a title left at its menu).
const WORLD_LOAD_WINDOW_MS: u64 = 600_000;

/// The menu's hold ended: opens the world-load window ([`in_world_load`]).
/// The clock is read only with `LARP_KEEP_WORLD_LOAD=1`.
fn note_hold_ended() {
    if keep_world_load() {
        HOLD_ENDED_MS.store(crate::host::now_ms().max(1), Ordering::Relaxed);
    }
}

/// Called when the detour of the title's render-phase build is placed.
pub(crate) fn render_phases_hooked() {
    PHASES_HOOKED.store(true, Ordering::Relaxed);
}

/// Whether a creation now falls in the world's load: the render-phase
/// detour is placed, the hold is over, the phases are not built yet, and
/// the hold ended less than [`WORLD_LOAD_WINDOW_MS`] ago. Without the
/// detour nothing would close the window, so it never opens.
fn in_world_load(hooked: bool, hold: bool, phases_done: bool, hold_ended_ms: u64, now_ms: u64) -> bool {
    hooked && !hold && !phases_done && hold_ended_ms != 0 && now_ms.saturating_sub(hold_ended_ms) < WORLD_LOAD_WINDOW_MS
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// Prewarm quad mask variants ([`Pending::quad_of`]) only for pipeline
/// keys a previous draw requested. Many pipelines share render targets
/// with fading draws but never use the mask. A first request for a new
/// variant is handled by [`ready`], including its usual cache lookup.
/// `LARP_QUAD_PREWARM=1` ([`quad_prewarm`]) adds the variant of every
/// pipeline that can take the mask.
fn listed() {
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("larp-pipelines-listed".into()).spawn(|| {
        let began = Instant::now();
        LISTED_COUNT.store(0, Ordering::Relaxed);
        // Before any listed pipeline is queued: those it names are then
        // passed over undescribed (`Pending::make`).
        super::manifest::load();
        let with_variant = super::created::quads();
        let [mut queued, mut variants] = [0u64; 2];
        // What is read here is also what the first save of the list needs
        // of the files (`super::created::seed`), so that the blobs' writer
        // does not read and key them again; only when both read whole.
        let read = super::blobs::dir().map(|dir| super::created::read_listed(dir, |pending| {
            let p = shared(pending);
            queue(&p);
            queued += 1;
            LISTED_COUNT.fetch_add(1, Ordering::Relaxed);
            // `LARP_QUAD_PREWARM=1`: also every pipeline that can take the
            // quad sample mask (the title's dithered fade-in), not only those
            // an earlier run's draw asked a variant of. An unseen variant is
            // not ready at its first fade-in draw: since v1.2.1 that draw is
            // drawn whole with the base pipeline until the workers have made
            // it (by default), or waits for it to be compiled on the draw
            // thread, 0.3-1.8 s each (83 of one run's 93 in-play compiles),
            // with `LARP_QUAD_VARIANT_WAIT=1`. Prewarmed, it is made here and
            // kept (`keeps_quad_variant`), so it is ready. Guessing is why it
            // is opt-in: #109 narrowed the startup prewarm to the variants
            // used before, as guessed ones caused real creations on warm
            // starts. `takes_quad_mask` keeps the guess to pipelines that can
            // take the mask at all.
            if let Some(g) = p.graphics.as_deref()
                && (with_variant.contains(p.key()) || (quad_prewarm() && g.takes_quad_mask()))
            {
                queue(&shared(Pending::quad_of(&p)));
                variants += 1;
            }
            p
        }));
        let without_shader = match read {
            Some(Ok(read)) => {
                let n = read.without_shader;
                super::created::seed(read);
                n
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "pipelines: the listed creations could not be read");
                0
            }
            None => 0,
        };
        tracing::info!(
            listed = queued + without_shader,
            queued,
            quad_mask_variants = variants,
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        publish_listed_queue(
            LISTED_COUNT.load(Ordering::Relaxed),
            &LISTED_COUNT,
            &LISTED_QUEUED,
        );
        if should_skip_cached_startup_wait(
            skip_cached_startup_wait(),
            LISTED_QUEUED.load(Ordering::Acquire),
            LISTED_COUNT.load(Ordering::Relaxed),
        ) {
            HOLD.store(false, Ordering::Relaxed);
            tracing::info!(
                listed = LISTED_COUNT.load(Ordering::Relaxed),
                "pipelines: cached pipelines continue warming in the background"
            );
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        publish_listed_queue(
            LISTED_COUNT.load(Ordering::Relaxed),
            &LISTED_COUNT,
            &LISTED_QUEUED,
        );
        if should_skip_cached_startup_wait(
            skip_cached_startup_wait(),
            LISTED_QUEUED.load(Ordering::Acquire),
            LISTED_COUNT.load(Ordering::Relaxed),
        ) {
            HOLD.store(false, Ordering::Relaxed);
            tracing::info!(
                listed = LISTED_COUNT.load(Ordering::Relaxed),
                "pipelines: cached pipelines continue warming in the background"
            );
        }
    }
    progress();
}

/// `LARP_QUAD_PREWARM=1`: [`listed`] and [`created`] also prewarm the quad
/// mask variant of every pipeline that can take the mask
/// (`GraphicsState::takes_quad_mask`), not only those a draw asked for in an
/// earlier run. Opt-in: upstream's #109 narrowed the startup prewarm to
/// previously used variants because guessing caused real creations on warm
/// starts. Since v1.2.1 every quad mask variant made is kept resident while
/// the commit headroom holds (`keeps_quad_variant`), so the guessed ones cost
/// memory too; the drawn-pipeline commit guard pauses that.
fn quad_prewarm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_quad_prewarm(std::env::var("LARP_QUAD_PREWARM").ok().as_deref());
        if on {
            tracing::info!("pipelines (LARP_QUAD_PREWARM): quad mask variants of every depth-tested triangle pipeline are prewarmed");
        }
        on
    })
}

/// The value of `LARP_QUAD_PREWARM`: on only for `1`.
fn parse_quad_prewarm(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Quad mask variants queued with their pipeline's creation before the
/// render phases (`LARP_QUAD_PREWARM`).
static QUAD_AT_CREATION: AtomicU64 = AtomicU64::new(0);

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// How many pipelines the previous-run list named (zero on a cold first run).
static LISTED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// The title's render phases are built ([`wait_until_all_made`] returned):
/// its creations from then are in play.
static PHASES_DONE: AtomicBool = AtomicBool::new(false);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
pub fn wait_until_all_made() {
    if should_skip_cached_startup_wait(
        skip_cached_startup_wait(),
        LISTED_QUEUED.load(Ordering::Acquire),
        LISTED_COUNT.load(Ordering::Relaxed),
    ) {
        tracing::info!(
            queued = WAITING.load(Ordering::Relaxed),
            "pipelines: not holding world start for cached pipelines; they continue in the background"
        );
        return;
    }
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    PHASES_DONE.store(true, Ordering::Relaxed);
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
    if keep_world_load() {
        tracing::info!(
            world_load_kept = WORLD_LOAD_KEPT.load(Ordering::Relaxed),
            world_load_marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed),
            "pipelines (LARP_KEEP_WORLD_LOAD): the world's load is over"
        );
    }
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the queue made.
fn finished() {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    let spawned = std::thread::Builder::new().name("larp-pipelines-progress".into()).spawn(|| {
        // The listing worker can already have finished work when this thread starts.
        let mut batch_from = 0;
        let mut previous = CacheCounts::default();
        let mut empty_since: Option<Instant> = None;
        let mut shown = None;
        let mut phase: u32 = 0;
        let mut last_commit_sample = Instant::now();
        let mut commit_warning_active = false;
        let mut play_clock = PlayClock::default();
        let mut adapt = Adapt::default();
        let mut learner = Learner::default();
        loop {
            let active = shown.is_some() || HOLD.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(if active { 45 } else { 250 }));
            if let Some(ceiling) = cycle_cap() {
                let frame = crate::frame::current();
                let play = play_clock.tick(frame, crate::draw::drawn());
                let cap = adapt.tick(ceiling, play);
                cycle(cap, frame, play);
                learner.tick();
            }
            if (keep_graphics_pipelines() || keep_drawn_pipelines_enabled())
                && last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL
            {
                last_commit_sample = Instant::now();
                if let Some(commit) = SystemCommit::sample() {
                    if keep_graphics_pipelines() {
                        let low = commit.headroom() < LOW_COMMIT_HEADROOM_BYTES;
                        if low && !commit_warning_active {
                            commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                        }
                        commit_warning_active = low;
                    }
                    if keep_drawn_pipelines_enabled() && drawn_commit_headroom_low(commit.headroom()) {
                        refresh_drawn_commit_guard();
                    }
                }
            }
            let waiting = WAITING.load(Ordering::Relaxed);
            let finished = FINISHED.load(Ordering::Relaxed);
            let made = finished.saturating_sub(batch_from);
            let of = made + waiting;
            let totals = CacheCounts::read();
            let counts = totals.since(previous);
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold && LISTED_QUEUED.load(Ordering::Acquire) && since.elapsed() >= HOLD_EMPTY {
                    note_hold_ended();
                    HOLD.store(false, Ordering::Relaxed);
                    let (shader_cache_hits, shader_cache_misses) = crate::shader_cache::counts();
                    // The `_s` times are thread-seconds summed over every
                    // thread since the start, as in the "host pipelines: all
                    // made" line: they run past the wall time with workers
                    // side by side.
                    let secs = |ns: &AtomicU64| ns.load(Ordering::Relaxed) as f64 / 1e9;
                    tracing::info!(
                        made,
                        resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                        loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed),
                        from_legacy_folder = super::blobs::ADOPTED.load(Ordering::Relaxed),
                        skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                        preloaded = MADE_FOR_DRIVER.load(Ordering::Relaxed),
                        live_graphics = LIVE_COUNT.load(Ordering::Relaxed),
                        blobs_in_memory = super::blobs::held_counts().0,
                        blobs_in_memory_mib = format_args!("{:.1}", super::blobs::held_counts().1 as f64 / 1048576.0),
                        created_without_blob = super::blobs::MADE.load(Ordering::Relaxed),
                        manifest_skipped = super::manifest::SKIPPED.load(Ordering::Relaxed),
                        translating_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[0])),
                        waiting_for_translations_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[1])),
                        workers_making_s = format_args!("{:.1}", secs(&WORKER_NS[1])),
                        pipeline_queue_peak = HOLD_PEAK.load(Ordering::Relaxed),
                        blob_writer_queue_peak = super::blobs::queue_peak(),
                        shader_cache_hits,
                        shader_cache_misses,
                        worker_priority_boosts = BOOSTS.load(Ordering::Relaxed),
                        "pipelines: every queued one is made, the title gets its input"
                    );
                    // Every program the title has created has its translation now: the
                    // translations of older builds can go (in the background, later).
                    crate::shader_cache::prune_stale();
                    if quad_prewarm() {
                        tracing::info!(
                            quad_variants_at_creation = QUAD_AT_CREATION.load(Ordering::Relaxed),
                            "pipelines (LARP_QUAD_PREWARM): quad mask variants queued with their pipeline's creation"
                        );
                    }
                    if preload_asked(std::env::var("LARP_PRELOAD").ok().as_deref()) {
                        preload_done(made);
                    }
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = finished;
                    previous = totals;
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if hold || of >= SHOWN_FROM {
                phase = phase.wrapping_add(1);
                shown = Some((made, of, counts));
                crate::overlay::show_at_top(progress_panel(made, of, counts, phase));
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        note_hold_ended();
        HOLD.store(false, Ordering::Relaxed);
    }
}

// These are cache operations, sampled independently of queue completion.
// A warm graphics entry can be skipped without loading or creating a PSO.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CacheCounts {
    loaded: u64,
    skipped: u64,
    new: u64,
}

impl CacheCounts {
    fn read() -> Self {
        Self {
            loaded: super::blobs::LOADED.load(Ordering::Relaxed),
            skipped: super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            new: super::blobs::MADE.load(Ordering::Relaxed),
        }
    }

    fn since(self, previous: Self) -> Self {
        Self {
            loaded: self.loaded.saturating_sub(previous.loaded),
            skipped: self.skipped.saturating_sub(previous.skipped),
            new: self.new.saturating_sub(previous.new),
        }
    }
}

fn progress_panel(made: u64, of: u64, counts: CacheCounts, phase: u32) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    use larp_core::i18n::{display_width, text};
    let title = text("overlay.preparing_pipelines");
    let count = format!("{made} / {of}");
    let detail = format!(
        "{} {}  {} {}  {} {}",
        text("overlay.pipelines_loaded"), counts.loaded,
        text("overlay.pipelines_skipped"), counts.skipped,
        text("overlay.pipelines_new"), counts.new,
    );
    let count_w = display_width(&count) as u16;
    let columns = 40
        .max(display_width(&detail) as u16)
        .max(display_width(title) as u16 + 2 + count_w);
    let filled = if of == 0 { u16::MAX } else { (made * u64::from(u16::MAX) / of) as u16 };
    Panel {
        columns,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: title.into(), tone: Tone::Text },
                    Span { column: columns - count_w, text: count, tone: Tone::Value },
                ],
            },
            Row {
                band: Band::Plain,
                spans: vec![Span { column: 0, text: detail, tone: Tone::Text }],
            },
            Row { band: Band::NyanMeter { filled, phase, thick: 24 }, spans: Vec::new() },
        ],
    }
    .fit(columns)
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::PipelineWaitUs, whole.as_micros() as u64);
}

fn wait(p: &Pending, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = larp_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

struct Queue {
    /// Compute pipelines, made ahead of the graphics variants: the slowest
    /// to make start with every worker free, not as the last few. (Each
    /// lane in the order queued: largest shaders first took a quarter
    /// longer, 2,164 s against 1,731 s for the whole set made anew.)
    compute_queued: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            compute_queued: VecDeque::new(),
            queued: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if p.computes() {
            self.compute_queued.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    /// The next pipeline for worker `worker` to make, marked as being made
    /// by it ([`Pending::maker`]) under the queue's lock.
    fn pop(&mut self, worker: usize) -> Option<Arc<Pending>> {
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        // A queued entry can have been asked for since, and claimed.
        let p = requested
            .or_else(|| {
                std::iter::from_fn(|| self.compute_queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| {
                std::iter::from_fn(|| self.queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        Some(p)
    }
}
static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            let waiting = WAITING.fetch_add(1, Ordering::Relaxed) + 1;
            PEAK.fetch_max(waiting, Ordering::Relaxed);
            HOLD_PEAK.fetch_max(waiting, Ordering::Relaxed);
        }
        AVAILABLE.notify_one();
    }
}

fn next(worker: usize) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(worker) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: one for each logical processor the
/// PC has, 32 at most, at the menu and in play alike
/// ([`default_workers_for`]). A worker is busy for the whole of a
/// compile (the driver's compiler runs on the calling thread), and the
/// workers stay below the title's threads' priority, so they take only the
/// time the title leaves; with a warm cache they have nothing to do. On a
/// 24-thread PC with 32 GB, 24 workers made the whole set anew after a
/// driver cache wipe in 4 min 21 s, the process at about 11 GB private at
/// most (2026-12-09). On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// On AMD a recorded driver compiler crash caps the default at 8 (larp #208). An explicit
/// `LARP_PRELOAD_THREADS` (or `LARP_PRELOAD_CPU`) value still wins and
/// sets one count for both: `low`, `medium`, `high`, `max` or a number.
fn worker_count() -> (usize, usize) {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let ram_gib = total_ram_gib();
    let default = default_workers_for(logical);
    let env_val = std::env::var("LARP_PRELOAD_THREADS")
        .or_else(|_| std::env::var("LARP_PRELOAD_CPU"))
        .ok();
    let asked = match env_val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => Some((logical / 4).max(1)),
        Some("medium" | "med") => Some((logical / 2).max(2)),
        Some("high") => Some((logical * 3 / 4).clamp(2, 24)),
        Some("max" | "full") => Some(logical.clamp(2, MOST_WORKERS)),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, 32)),
        None => None,
    };
    let (workers, while_held) = match asked {
        Some(n) => (n, n),
        None => {
            let mut workers = default;
            let mut while_held = hold_workers_for(logical);
            if amd_host() {
                let rdna4 = amd_rdna4_host();
                let crashed_before = amd_parallel_crash_recorded();
                if crashed_before {
                    workers = workers.min(AMD_SAFE_WORKERS);
                    while_held = while_held.min(AMD_SAFE_WORKERS);
                }
                tracing::info!(
                    workers,
                    while_held,
                    logical,
                    rdna4,
                    crashed_before,
                    "host pipeline workers: AMD uses CPU/RAM defaults until a compiler crash on this driver (fallback: {AMD_SAFE_WORKERS}) \
                     (amdxc64, larp #208; LARP_PRELOAD_THREADS wins)"
                );
            }
            (workers, while_held)
        }
    };
    tracing::info!(workers, while_held, logical, ram_gib = ?ram_gib, "host pipeline workers: started");
    (workers, while_held)
}

/// Installed physical RAM in GiB (rounded down), or `None` if unavailable.
pub(super) fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `dwLength` is initialized to the struct's exact size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
        Some(mem.ullTotalPhys >> 30)
    } else {
        None
    }
}

/// Default pipeline compiler worker count: one for each logical processor,
/// at least 2, at most [`MOST_WORKERS`], whatever the PC's memory. The
/// process's memory while the pipelines are made is mostly the title's own:
/// a cold run peaked at 13.6 GB private with 10 workers, and a warm one at
/// 12.9 GB with 24 (24 threads, 32 GB, 2026-12-10), so fewer workers on a
/// PC with less memory would cost time and save little.
///
/// Measured on 12 threads with 32 GiB, the whole set made anew (83,961
/// pipelines, the driver's own cache empty): 8 workers 2,104 s and 9.9 GB
/// private at most, 9 workers 1,854 s and 9.5 GB, 12 workers 1,723 s and
/// 11.5 GB with 13 GB of the PC's memory still free.
/// 24 threads with 32 GiB: 24 workers, 4 min 21 s and about 11 GB private
/// at most (the driver's cache empty, larp's own warm).
fn default_workers_for(logical: usize) -> usize {
    logical.clamp(2, MOST_WORKERS)
}

/// The most pipeline workers by default: well inside the workers a waiting
/// thread can raise ([`BOOSTABLE`]) and those the compiler guard tells apart
/// over the run, replacements included ([`MAX_SLOTS`]).
const MOST_WORKERS: usize = 32;

/// How many workers make pipelines while the title is held at its menu
/// ([`holding_input`]): the same as in play ([`default_workers_for`]), so
/// none leave when the hold ends.
fn hold_workers_for(logical: usize) -> usize {
    default_workers_for(logical)
}

/// Whether worker `index` leaves: one of those only the hold has
/// ([`hold_workers_for`]), once the hold is over, or one past `cap`
/// ([`CRASH_CAP`], lowered after the AMD compiler crashed).
fn leaves(index: usize, steady: usize, holding: bool, cap: usize) -> bool {
    index >= cap || (index >= steady && !holding)
}

/// Pipeline workers an AMD host keeps where its compiler is known to crash
/// under parallel load on the current driver.
const AMD_SAFE_WORKERS: usize = 8;

/// The most numbered workers that stay: lowered to [`AMD_SAFE_WORKERS`]
/// when the guard catches the AMD compiler crashing ([`lost`]).
static CRASH_CAP: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Whether the host GPU is RDNA 4 (Radeon RX 9000 series, Radeon AI PRO
/// R9000), where the driver's compiler crashed under parallel load (#208):
/// by its PCI device id (`crate::amdgen`, iceboerg00/larp-amd 9e3068f7); a
/// card the table does not know, by its adapter name as before.
fn amd_rdna4_host() -> bool {
    static RDNA4: OnceLock<bool> = OnceLock::new();
    *RDNA4.get_or_init(|| {
        amd_host()
            && match crate::amdgen::host() {
                Some(generation) => generation == crate::amdgen::AmdGen::Rdna4,
                None => crate::host::host().and_then(|h| h.adapter_name()).is_some_and(|n| is_rdna4_name(&n)),
            }
    })
}

/// "AMD Radeon RX 9070 XT", "RX 9060 XT", "Radeon AI PRO R9700": RDNA 4.
fn is_rdna4_name(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    let numbers_after = |marker: &str| -> Vec<String> {
        up.match_indices(marker)
            .filter_map(|(at, m)| {
                let digits: String = up[at + m.len()..].trim_start().chars().take_while(char::is_ascii_digit).collect();
                (!digits.is_empty()).then_some(digits)
            })
            .collect()
    };
    numbers_after("RX").iter().any(|d| d.len() == 4 && d.starts_with("90"))
        || numbers_after("AI PRO R").iter().any(|d| d.len() == 4 && d.starts_with('9'))
}

/// A record, beside the pipeline blobs, of the AMD compiler crashing under
/// parallel load: one [`warm_fingerprint`] per line, so a driver or
/// translator update tries the full count again.
const AMD_CRASH_FILE: &str = "amd-parallel-crash.txt";

fn amd_parallel_crash_recorded() -> bool {
    let fingerprint = warm_fingerprint();
    super::blobs::dir()
        .and_then(|d| std::fs::read_to_string(d.join(AMD_CRASH_FILE)).ok())
        .is_some_and(|text| text.lines().any(|line| line.trim() == fingerprint))
}

fn record_amd_parallel_crash() {
    use std::io::Write;
    let Some(dir) = super::blobs::dir() else { return };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(AMD_CRASH_FILE)) {
        let _ = writeln!(file, "{}", warm_fingerprint());
    }
}

/// Whether the pipeline workers use every core rather than only a hybrid
/// host's lesser ones: always, unless `LARP_WORKER_PLACEMENT=always`.
/// Whenever they have work, compiling is what the player waits on (at the
/// menu, or a hitch in play), and pinning it to the E-cores left the P-cores
/// idle (an i5-13600K made 35 cache files in 20 s on its 8 E-cores, 61 on
/// every core). They went back to the E-cores past 20,000 pipelines made
/// or loaded before, which a driver cache wipe passes with larp's own blobs
/// warm and the driver's compiles still to do. They stay below the title's
/// threads' priority, and with nothing to make they take no time.
/// `LARP_WORKER_PLACEMENT=off`: no placement at all.
fn all_cores_now() -> bool {
    all_cores_for(larp_core::placement::placement_always())
}

fn all_cores_for(always: bool) -> bool {
    !always
}

/// The pipeline workers' stack size, if not the default (2 MiB).
///
/// The host driver compiles on these threads: under Wine, vkd3d-proton's
/// DXIL to SPIR-V translation recurses deep enough to pass 2 MiB on some of
/// the title's programs (taken from the Darner fork, `0a7cc751e`).
/// `LARP_WORKER_STACK_MB=<n>` sets it (`0`: the default); unset, 64 MiB
/// under Wine, the default elsewhere. Reserved, not committed: it costs
/// address space, not memory.
fn worker_stack() -> Option<usize> {
    let mb = std::env::var("LARP_WORKER_STACK_MB").ok().and_then(|v| v.trim().parse::<usize>().ok());
    match mb {
        Some(0) => None,
        Some(mb) => Some(mb.min(1024) << 20),
        None => crate::host::on_wine().then_some(64 << 20),
    }
}

/// A thread builder with [`worker_stack`]'s stack: for a thread the host driver
/// may compile pipelines on (the pipeline workers, the list translators).
pub(crate) fn worker_builder() -> std::thread::Builder {
    let builder = std::thread::Builder::new();
    match worker_stack() {
        Some(stack) => builder.stack_size(stack),
        None => builder,
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        guard_start();
        let (steady, while_held) = worker_count();
        for i in 0..while_held {
            running |= spawn_worker_slot(i, steady);
        }
        running
    })
}

/// Starts one pipeline worker. A worker the driver's compiler crashes under
/// never returns (see [`guard_start`]): `lost` replaces it with one of
/// these.
fn spawn_worker_slot(index: usize, steady: usize) -> bool {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let spawned = worker_builder().name(format!("larp-pipelines-{slot}")).spawn(move || {
        WORKER_SLOT.set(slot);
        register_worker(slot);
        // Its lock and mark ([`PRIORITY_LOCKS`], [`BOOSTED`]); a worker past
        // them (a replacement for one the compiler crashed under, [`lost`])
        // has its own, which no waiter raises by.
        let spare = (Mutex::new(()), AtomicU8::new(BOOST_NONE));
        let (lock, mark) = match (PRIORITY_LOCKS.get(slot), BOOSTED.get(slot)) {
            (Some(lock), Some(mark)) => (lock, mark),
            _ => (&spare.0, &spare.1),
        };
        // On a hybrid host these workers use every core, unless asked to keep
        // to the lesser cores ([`all_cores_now`]; KittyGasm K13).
        let mut on_lesser: Option<bool> = None;
        let mut raised: Option<bool> = None;
        loop {
            // Every worker, the replacement of one the compiler crashed under too,
            // keeps its place in the pool's limits (KittyGasm 27f9c3df, K29).
            if leaves(index, steady, holding_input(), CRASH_CAP.load(Ordering::Relaxed)) {
                WORKERS.fetch_sub(1, Ordering::Relaxed);
                return;
            }
            let asked = Instant::now();
            let p = next(slot);
            let lesser = !all_cores_now();
            if on_lesser != Some(lesser) {
                on_lesser = Some(lesser);
                larp_core::placement::place_current_thread(lesser);
                if lesser {
                    static SAID: OnceLock<()> = OnceLock::new();
                    let _ = SAID.get_or_init(|| {
                        tracing::info!(
                            cached = super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed),
                            "host pipeline workers: on the lesser cores of a hybrid host (LARP_WORKER_PLACEMENT=always)"
                        );
                    });
                }
            }
            // A draw asked for it before this worker took it: raised from the
            // start, and set back after it ([`after_made`]).
            if boost_on_pop(lock, mark, &p, || set_own_thread_priority(true)) {
                BOOSTS.fetch_add(1, Ordering::Relaxed);
            }
            // Below the title's own threads (loading, recording), but not
            // while it is held at its menu, where it has little to do
            // ([`raise_in_hold`]); not over a raise a waiter made meanwhile
            // ([`set_own_priority`]).
            let want = raised_now(holding_input(), raise_in_hold());
            raised = set_own_priority(lock, mark, raised, want, |normal| {
                set_own_thread_priority(normal);
            });
            let began = Instant::now();
            BUSY.fetch_add(1, Ordering::Relaxed);
            {
                // Cleared however `make` ends: no stale maker for a waiter
                // to raise. If the compiler crashes in here this thread never
                // returns: `lost` accounts for what follows for it.
                let _making = Making::new(&p.maker, worker_id(slot));
                let _compile = Compile::begin(slot, &p, index, steady);
                p.make();
            }
            BUSY.fetch_sub(1, Ordering::Relaxed);
            // Raised by a waiter: only the worker sets itself back, at its
            // next pipeline ([`after_made`]).
            raised = after_made(lock, mark, raised);
            let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
            WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
            WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
            finished();
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "host pipeline workers: one not started");
        false
    } else {
        WORKERS.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Whether the workers run at normal priority while the title is held at
/// its menu ([`holding_input`]), and below normal only from then on.
/// `LARP_PIPELINE_HOLD_PRIORITY=normal|below`.
fn raise_in_hold() -> bool {
    static RAISE: OnceLock<bool> = OnceLock::new();
    *RAISE.get_or_init(|| parse_raise_in_hold(std::env::var("LARP_PIPELINE_HOLD_PRIORITY").ok().as_deref()))
}

fn parse_raise_in_hold(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("normal" | "1") => true,
        Some("below" | "below_normal" | "0") => false,
        _ => RAISE_IN_HOLD_DEFAULT,
    }
}

const RAISE_IN_HOLD_DEFAULT: bool = false;

/// Whether a worker runs at normal priority for the pipeline it makes next.
fn raised_now(holding: bool, raise_in_hold: bool) -> bool {
    holding && raise_in_hold
}
/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];


/// Workers a waiting thread can raise ([`boost_maker`]); any past these
/// keep their own priority throughout.
const BOOSTABLE: usize = 64;

/// Each worker's thread, duplicated with only the rights to set and read
/// its priority ([`register_worker`]); 0 before it starts or if that
/// failed. Never closed: a waiter may hold one it just read, and a closed
/// handle's value can be reused for another object; a thread that left
/// keeps a valid handle its priority calls fail on.
static WORKER_HANDLES: [AtomicUsize; BOOSTABLE] = [const { AtomicUsize::new(0) }; BOOSTABLE];

/// Boost state per worker in [`BOOSTED`]: unboosted, provisionally
/// checking ownership under [`PRIORITY_LOCKS`], or raised to normal priority.
/// Separating `BOOST_CHECKING` from `BOOST_RAISED` keeps `after_made`
/// lock-free when unboosted without letting a stale waiter's provisional
/// check make a live waiter (or `boost_on_pop`) skip raising on its
/// lock-free fast path.
const BOOST_NONE: u8 = 0;
const BOOST_CHECKING: u8 = 1;
const BOOST_RAISED: u8 = 2;

/// Workers raised to normal priority by a thread waiting for the pipeline
/// they make ([`boost_maker`]), until they set themselves back
/// ([`after_made`]). Set and cleared only under the worker's lock
/// ([`PRIORITY_LOCKS`]); read without it only to skip taking it.
static BOOSTED: [AtomicU8; BOOSTABLE] = [const { AtomicU8::new(BOOST_NONE) }; BOOSTABLE];

/// Taken around each change of worker `i`'s priority and of its mark in
/// [`BOOSTED`], by the worker and by the threads that raise it: every
/// priority call on one worker is ordered by it, so a worker never sets
/// itself back over a raise it has not seen, and a raise never lands after
/// the worker is done with the pipeline it was for. Not taken by a worker
/// whose priority stays as it knows it, nor by a waiter that finds it marked.
static PRIORITY_LOCKS: [Mutex<()>; BOOSTABLE] = [const { Mutex::new(()) }; BOOSTABLE];

/// Worker `i`'s id in [`Pending::maker`]: its index plus one.
fn worker_id(i: usize) -> u32 {
    u32::try_from(i + 1).unwrap_or(u32::MAX)
}

/// Sets the calling worker's own priority: normal, or below normal.
/// Whether it was set.
fn set_own_thread_priority(normal: bool) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let priority = if normal { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL };
    // SAFETY: a plain call on our own thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

/// Keeps worker `i`'s thread handle for [`boost_maker`] (on the worker's own thread).
fn register_worker(i: usize) {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    };
    let Some(slot) = WORKER_HANDLES.get(i) else { return };
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates this thread's pseudo handle into a real one, for
    // this process, with no options.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
        )
    } != 0;
    if duplicated {
        slot.store(handle as usize, Ordering::Release);
    } else {
        tracing::debug!(worker = i, "host pipeline workers: no handle to raise one by, waits on it are not boosted");
    }
}

/// The worker a thread waiting for a pipeline raises: the one making it
/// (`maker`, its index plus one, [`Pending::maker`]), unless it is made or
/// past [`BOOSTABLE`].
fn boost_target(maker: u32, made: bool) -> Option<usize> {
    let i = usize::try_from(maker).ok()?.checked_sub(1)?;
    (!made && i < BOOSTABLE).then_some(i)
}

/// Raises a worker (`raise`) and marks it raised (`mark`), under its lock
/// (`lock`), if it is not marked yet and still makes the pipeline the raise
/// is for (`still_making`): whether it raised it. A `raise` that fails
/// (false) leaves it unmarked. Once at most, never retried: the worker
/// clears the mark and sets itself back only under the same lock
/// ([`after_made`], [`set_own_priority`]), so no raise lands unmarked after
/// it set itself back, and none outlasts the pipeline it was for.
///
/// `BOOST_CHECKING` is stored before `still_making` looks, as the worker
/// gives the pipeline up ([`Making`]) before it looks at the mark
/// ([`after_made`]), all sequentially consistent: either the worker sees
/// `!= BOOST_NONE` and waits for the lock to clear it, or `still_making`
/// sees the pipeline given up and the mark returns to `BOOST_NONE` with no
/// raise. Because the lock-free fast path only skips on `BOOST_RAISED`, a
/// stale waiter checking an already-finished pipeline never causes a
/// concurrent live waiter or `boost_on_pop` to skip raising.
fn raise_marked(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    still_making: impl FnOnce() -> bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    if mark.load(Ordering::Acquire) == BOOST_RAISED {
        return false;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return false;
    }
    mark.store(BOOST_CHECKING, Ordering::SeqCst);
    if still_making() && raise() {
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        return true;
    }
    mark.store(BOOST_NONE, Ordering::SeqCst);
    false
}

/// A worker's priority as it knows it (`raised`, [`raised_now`]) after a
/// pipeline: forgotten if a waiter raised it meanwhile (`mark`), so the
/// worker sets it again before its next pipeline. Waiters only raise; only
/// the worker lowers itself. Its lock (`lock`) is taken only when
/// `mark != BOOST_NONE`.
fn after_made(lock: &Mutex<()>, mark: &AtomicU8, raised: Option<bool>) -> Option<bool> {
    if mark.load(Ordering::SeqCst) == BOOST_NONE {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.swap(BOOST_NONE, Ordering::SeqCst) == BOOST_RAISED { None } else { raised }
}

/// Sets a worker's own priority (`set`, normal if true) to `want` for its
/// next pipeline, unless it has it already as it knows it (`raised`), or a
/// waiter raised it (`mark`): raised, it stays so until [`after_made`].
/// The priority it knows then. Under its lock (`lock`) only to change it,
/// so no waiter's raise falls between the look at the mark and the change.
fn set_own_priority(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    raised: Option<bool>,
    want: bool,
    set: impl FnOnce(bool),
) -> Option<bool> {
    if raised == Some(want) {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return raised;
    }
    set(want);
    Some(want)
}

/// Raises a worker that just took `p` ([`Queue::pop`]) itself (`raise`), if
/// a draw asked for `p` before ([`ready`] marks the ask before it queues it,
/// under the queue's lock): whether it did ([`raise_marked`]). A thread that
/// waits for `p` and looks at its maker later ([`boost_maker`]) finds it
/// marked and leaves it.
fn boost_on_pop(lock: &Mutex<()>, mark: &AtomicU8, p: &Pending, raise: impl FnOnce() -> bool) -> bool {
    p.asked.load(Ordering::Relaxed) != u64::MAX && raise_marked(lock, mark, || true, raise)
}

/// Raises the worker making `p` (`raise`, given its index), through its
/// lock and mark in `locks` and `marks` ([`raise_marked`]): whether it did.
/// Its maker is looked at again under the lock, so a worker that finished
/// `p` or gave it up to another meanwhile is left as it is.
fn boost_maker_in(p: &Pending, locks: &[Mutex<()>], marks: &[AtomicU8], raise: impl FnOnce(usize) -> bool) -> bool {
    let target = || boost_target(p.maker.load(Ordering::SeqCst), p.is_made());
    let Some(i) = target() else { return false };
    let (Some(lock), Some(mark)) = (locks.get(i), marks.get(i)) else { return false };
    raise_marked(lock, mark, || target() == Some(i), || raise(i))
}

/// Raises the worker making `p` to normal priority, for a thread that waits
/// for it: a below-normal worker is otherwise preempted by the title's own
/// threads while the title's render thread waits on it (priority
/// inversion). Once per worker until it sets itself back ([`after_made`]);
/// never one that is done with `p` ([`boost_maker_in`]).
fn boost_maker(p: &Pending) {
    let raised = boost_maker_in(p, &PRIORITY_LOCKS, &BOOSTED, |i| {
        let handle = WORKER_HANDLES[i].load(Ordering::Acquire);
        // SAFETY: a handle of ours with the right to set the priority, never closed.
        handle != 0
            && unsafe {
                use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
                SetThreadPriority(handle as windows_sys::Win32::Foundation::HANDLE, THREAD_PRIORITY_NORMAL) != 0
            }
    });
    if raised {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Workers raised by a waiting thread ([`boost_maker`]), since the start.
static BOOSTS: AtomicU64 = AtomicU64::new(0);

/// Gives up a pipeline's maker (`slot`, [`Pending::maker`]) when the worker
/// whose id it holds (`id`, [`worker_id`]) is done with it, however
/// [`Pending::make`] ends. Left to another worker that took it since: one
/// released unasked ([`Pending::release_if_unasked`]) can be asked for,
/// queued and taken again before the worker that released it gets here.
struct Making<'a> {
    slot: &'a AtomicU32,
    id: u32,
}

impl<'a> Making<'a> {
    fn new(slot: &'a AtomicU32, id: u32) -> Self {
        Self { slot, id }
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        // Sequentially consistent, before the worker looks at its mark
        // ([`raise_marked`]).
        let _ = self.slot.compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}


/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The most pipelines waiting at once since the start: never reset, unlike
/// [`PEAK`] ([`say_drained`]); said when the hold ends ([`progress`]).
static HOLD_PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            skipped_compiler_crash_list = SKIPPED_BAD.load(Ordering::Relaxed),
            workers_lost_to_compiler_crashes = GUARD_CAUGHT.load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 3/4). Skipped automatically
/// on AMD GPUs unless `LARP_AMD_GLASS_PREPASS=1`.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// The title's heat-haze pass (the shimmer drawn over hot air): left out by default on every card,
/// as Darner does, where route passes with it running showed shadows flickering here and there
/// and none with it left out. Ported from Darner (TrustNo1, git.gtahub.st/trustno1/Darner,
/// `d99a4b121`, GPL-3.0-or-later): its `DARNER_LEAVE_OUT` default. Program hashes are made the
/// same way in both (the container's BLAKE3, 16 hex digits). `LARP_HEAT_HAZE=1` keeps it.
const HEAT_HAZE: &str = "731a39171b568298";

/// Parses `LARP_LEAVE_OUT` hashes (with an optional `0x` prefix) and invalid entries.
fn parse_leave_out(value: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut hashes = Vec::new();
    let mut invalid = Vec::new();
    for raw in value.unwrap_or_default().split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let hash = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token)
            .to_ascii_lowercase();
        if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        } else {
            invalid.push(token.to_owned());
        }
    }
    (hashes, invalid)
}

/// Shader hashes whose pipelines are skipped via `LARP_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("LARP_LEAVE_OUT").ok();
        let (hashes, invalid) = parse_leave_out(value.as_deref());
        if !invalid.is_empty() {
            tracing::warn!(
                invalid = ?invalid,
                valid = hashes.len(),
                "LARP_LEAVE_OUT ignored invalid shader hash entries"
            );
        }
        hashes
    })
}

fn amd_glass_left_out(hashes: &[&str]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_AMD_GLASS_PREPASS").is_some_and(|v| v == "1")) {
        return false;
    }
    if !hashes.iter().any(|h| h.eq_ignore_ascii_case(AMD_GLASS_PREPASS)) {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()))
}

/// Whether the heat-haze pass is left out of a pipeline of these shader hashes: unless kept
/// (`LARP_HEAT_HAZE=1`, [`heat_haze_kept`]), any pipeline [`HEAT_HAZE`] is a stage of.
fn heat_haze_left_out_of<'a>(kept: bool, mut hashes: impl Iterator<Item = &'a str>) -> bool {
    !kept && hashes.any(|h| h.eq_ignore_ascii_case(HEAT_HAZE))
}

/// `LARP_HEAT_HAZE=1` (or `on`, `true`, `yes`) keeps the heat-haze pass ([`HEAT_HAZE`]).
fn heat_haze_kept(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn heat_haze_left_out(hashes: &[&str]) -> bool {
    static KEPT: OnceLock<bool> = OnceLock::new();
    let kept = *KEPT.get_or_init(|| {
        let kept = heat_haze_kept(std::env::var("LARP_HEAT_HAZE").ok().as_deref());
        tracing::info!(
            kept,
            "pipelines: the heat-haze pass (731a39171b568298) is {} (LARP_HEAT_HAZE=1 keeps it; Darner leaves it              out: shadows flickered with it running)",
            if kept { "kept" } else { "left out" }
        );
        kept
    });
    heat_haze_left_out_of(kept, hashes.iter().copied())
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    let hashes: smallvec::SmallVec<[&str; 4]> = shaders.iter().map(|s| s.hash.as_str()).collect();
    left_out_of(&hashes)
}

/// Whether `larp prepare` leaves out the pipeline of the program `hash` (16 hex digits), by the
/// rules a run leaves pipelines out by ([`left_out`]): its compiler must never see what the run
/// keeps from it (the AMD glass prepass crashes `amdxc64`).
pub fn left_out_of_preparation(hash: &str) -> bool {
    left_out_of(&[hash]).is_some()
}

/// Why a pipeline of the programs `hashes` is left out, if it is.
fn left_out_of(hashes: &[&str]) -> Option<&'static str> {
    if !leave_out().is_empty() && hashes.iter().any(|h| leave_out().iter().any(|l| l == h)) {
        return Some("named in LARP_LEAVE_OUT");
    }
    if amd_glass_left_out(hashes) {
        return Some("AMD amdxc64 breakable-glass prepass crash workaround (LARP_AMD_GLASS_PREPASS=1 keeps it)");
    }
    if heat_haze_left_out(hashes) {
        return Some("heat-haze pass: shadows flickered with it running (from Darner; LARP_HEAT_HAZE=1 keeps it)");
    }
    None
}

/// Compiler crashes and hangs recorded by the runtime guard, one per line
/// (`warm-bad.txt` beside the pipeline blobs). Ported from RedHex's
/// `pipeline/known.rs`, from eikkapine/jaxe amd 09023980: recorded entries
/// use `<key> fp=<fingerprint> ...` so older binaries still see the key in
/// column one while translator updates retry them automatically; bare
/// `<key> ...` lines remain compatible and `#` begins a comment.
pub(crate) const WARM_BAD_FILE: &str = "warm-bad.txt";

/// Pipelines not made for being on the warm-bad list: the driver's compiler
/// crashed on them before.
static SKIPPED_BAD: AtomicU64 = AtomicU64::new(0);
/// Workers the driver's compiler crashed under and `lost` replaced.
static GUARD_CAUGHT: AtomicU64 = AtomicU64::new(0);

/// The keys of the pipelines the driver's compiler crashed or hung on.
/// Loaded on first use; `LARP_WARM_BAD=0` leaves the file unread.
static BAD_KEYS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Whether `warm-bad.txt` is ignored (`LARP_WARM_BAD=0`).
fn warm_bad_disabled() -> bool {
    std::env::var("LARP_WARM_BAD").is_ok_and(|v| v.trim() == "0")
}

/// Whether the host GPU is an AMD card (read-only use of the existing host
/// detector; `host.rs` is untouched by this lane).
fn amd_host() -> bool {
    static AMD: OnceLock<bool> = OnceLock::new();
    *AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()))
}

/// What a warm-bad entry depends on besides the title: the translator with
/// its settings, the crate build, the host vendor and its driver's version.
/// A translator or driver update retries guarded pipelines automatically;
/// bare-key lines apply regardless.
fn warm_fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    for source in [larp_shader::SOURCES] {
        h.update(&(source.len() as u64).to_le_bytes());
        h.update(source.as_bytes());
    }
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(&[u8::from(amd_host())]);
    h.update(&driver_version().to_le_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// The host adapter's user-mode driver version (DXGI's
/// `CheckInterfaceSupport`), 0 when it is not told.
fn driver_version() -> i64 {
    static VERSION: OnceLock<i64> = OnceLock::new();
    *VERSION.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::Interface;
        let Some(host) = crate::host::host() else {
            return 0;
        };
        // SAFETY: plain factory and adapter queries for a live device.
        unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .and_then(|adapter| adapter.CheckInterfaceSupport(&IDXGIDevice::IID))
                .unwrap_or(0)
        }
    })
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Formats a `warm-bad.txt` entry with the pipeline key in column one (so
/// older binaries still quarantine the key) and a tagged fingerprint so
/// translator updates retry it automatically.
fn format_bad_entry(key: &str, fingerprint: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("{key} fp={fingerprint}")
    } else {
        format!("{key} fp={fingerprint} {reason}")
    }
}

/// Pipeline keys from `warm-bad.txt` that apply to `fingerprint`.
///
/// Blank lines and `#` comments are ignored. Entries tagged with a
/// fingerprint (`<key> fp=<16-hex-fingerprint> ...`, or
/// `<16-hex-fingerprint> <32-hex-key> ...`) apply only when their
/// fingerprint matches `fingerprint`, so a translator update
/// automatically retries them. Legacy or manually added bare-key lines
/// (`<key> ...`) continue to apply regardless of fingerprint.
fn parse_bad_keys(text: &str, fingerprint: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        if let Some(second) = parts.next() {
            if let Some(fp) = second.strip_prefix("fp=")
                && is_hex(fp, 16)
            {
                if fp == fingerprint {
                    keys.insert(first.to_owned());
                }
                continue;
            }
            if is_hex(first, 16) && is_hex(second, 32) {
                if first == fingerprint {
                    keys.insert(second.to_owned());
                }
                continue;
            }
        }
        keys.insert(first.to_owned());
    }
    keys
}

/// A first crash of `key`'s pipeline under `fingerprint`: a comment line, so
/// it leaves nothing out by itself ([`parse_bad_keys`] and older builds skip
/// `#` lines).
fn strike_line(key: &str, fingerprint: &str, shaders: &str) -> String {
    format!("# strike {key} fp={fingerprint} ended the compiler once: {shaders}")
}

/// Whether `listed` holds a strike for `key` under `fingerprint`.
fn has_strike(listed: &str, key: &str, fingerprint: &str) -> bool {
    let tag = format!("fp={fingerprint}");
    listed.lines().any(|line| {
        let mut parts = line.trim_start().strip_prefix("# strike ").into_iter().flat_map(str::split_whitespace);
        parts.next() == Some(key) && parts.next() == Some(tag.as_str())
    })
}

fn bad_keys<R>(f: impl FnOnce(&mut HashSet<String>) -> R) -> R {
    let mut keys = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = keys.get_or_insert_with(|| {
        if warm_bad_disabled() {
            return Default::default();
        }
        let listed = super::blobs::dir()
            .and_then(|d| std::fs::read_to_string(d.join(WARM_BAD_FILE)).ok())
            .unwrap_or_default();
        if listed.is_empty() {
            return Default::default();
        }
        parse_bad_keys(&listed, &warm_fingerprint())
    });
    f(keys)
}

fn is_bad_key(key: &str) -> bool {
    bad_keys(|keys| keys.contains(key))
}

/// Whether the driver's compiler crashes are caught
/// (`LARP_COMPILER_GUARD=0`: not).
fn guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_COMPILER_GUARD").map_or(true, |v| v.trim() != "0"))
}

/// Worker threads that can be told apart by the guard, over the run.
const MAX_SLOTS: usize = 128;
/// Per worker slot: its compile crashed (set in the handler), where.
static CRASHED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static FAULT_ADDR: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static FAULT_RIP: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The event the handler signals (a Win32 handle).
static CRASH_EVENT: AtomicUsize = AtomicUsize::new(0);
/// What each slot's worker is making. Never locked by the handler.
/// Keep the pool position when replacing a worker so both limits still apply.
struct ActiveJob {
    pipeline: Arc<Pending>,
    index: usize,
    steady: usize,
}

/// What each slot's worker is making. Never locked by the handler.
static ACTIVE_JOBS: Mutex<Vec<Option<ActiveJob>>> = Mutex::new(Vec::new());

thread_local! {
    /// This worker's slot (`usize::MAX`: none).
    static WORKER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// Whether this thread is inside the compile of a pipeline.
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A worker's compile of `p`: noted for the guard while it lasts.
struct Compile {
    slot: usize,
}

impl Compile {
    fn begin(slot: usize, p: &Arc<Pending>, index: usize, steady: usize) -> Compile {
        if slot < MAX_SLOTS && guard_on() {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if jobs.len() < MAX_SLOTS {
                jobs.resize_with(MAX_SLOTS, || None);
            }
            jobs[slot] = Some(ActiveJob { pipeline: p.clone(), index, steady });
            COMPILING.set(true);
        }
        Compile { slot }
    }
}

impl Drop for Compile {
    fn drop(&mut self) {
        if COMPILING.replace(false) && self.slot < MAX_SLOTS {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(self.slot) {
                *job = None;
            }
        }
    }
}

/// Installs the handler for the driver's compiler crashing (AMD's does on an
/// RX 9070 XT, and not on the same pipelines in every run: an access of the
/// first pages in `amdxc64.dll`, larp #208) and the thread that deals with
/// what it left. The handler does the least there is: it notes where,
/// signals, and leaves the worker asleep for good. No allocation, no lock,
/// no file: the crash may have been under any of them. The watcher puts the
/// pipeline on the list of those left out (`warm-bad.txt`), says it is not
/// made and starts another worker.
fn guard_start() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !guard_on() {
        return;
    }
    ONCE.call_once(|| {
        // Only AMD's D3D12 compiler is known to crash so (#208): with no
        // `amdxc64.dll` in the process (other vendors, Wine/vkd3d) nothing
        // is caught, and where it is loaded only faults inside it are.
        let Some((base, end)) = amdxc_range() else {
            tracing::info!("the driver's compiler guard is not installed: amdxc64.dll is not loaded (not an AMD D3D12 driver)");
            return;
        };
        AMDXC_BASE.store(base, Ordering::Relaxed);
        AMDXC_END.store(end, Ordering::Release);
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("no event for the driver's compiler crashes: they are not caught");
            return;
        }
        CRASH_EVENT.store(event as usize, Ordering::Release);
        let spawned = std::thread::Builder::new().name("larp-pipeline-watch".into()).spawn(watch);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the driver's compiler crashes: they are not caught");
            return;
        }
        // SAFETY: a handler that lives as long as the process.
        unsafe {
            AddVectoredExceptionHandler(1, Some(compiler_crashed));
        }
        tracing::info!("the driver's compiler crashing on a worker is caught (LARP_COMPILER_GUARD=0: not)");
    });
}

/// Where `amdxc64.dll` is mapped, `[base, end)`: set once by [`guard_start`]
/// before the handler is added, read by the handler without a lock.
static AMDXC_BASE: AtomicU64 = AtomicU64::new(0);
static AMDXC_END: AtomicU64 = AtomicU64::new(0);

/// The range `amdxc64.dll` is mapped at, if it is loaded.
fn amdxc_range() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::ProcessStatus::{K32GetModuleInformation, MODULEINFO};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let name: Vec<u16> = "amdxc64.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the module, if found, stays loaded with
    // the device, and the query only fills `info`.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut info: MODULEINFO = std::mem::zeroed();
        if K32GetModuleInformation(GetCurrentProcess(), module, &mut info, std::mem::size_of::<MODULEINFO>() as u32) == 0 {
            return None;
        }
        let base = info.lpBaseOfDll as u64;
        Some((base, base + u64::from(info.SizeOfImage)))
    }
}

/// The handler: a worker inside a compile read or wrote one of the first
/// pages, at an instruction of `amdxc64.dll`. See [`guard_start`].
unsafe extern "system" fn compiler_crashed(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH;
    use windows_sys::Win32::System::Threading::{SetEvent, Sleep};
    // SAFETY: the system passes a live record.
    unsafe {
        let record = &*(*info).ExceptionRecord;
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || record.NumberParameters < 2
            || record.ExceptionInformation[1] >= 0x10000
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if !COMPILING.try_with(|c| c.get()).unwrap_or(false) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // Only a fault of AMD's compiler itself: any other code's access
        // violation is left to its own handlers (or to end the run).
        #[cfg(target_arch = "x86_64")]
        {
            let rip = (*(*info).ContextRecord).Rip;
            if rip < AMDXC_BASE.load(Ordering::Relaxed) || rip >= AMDXC_END.load(Ordering::Acquire) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
        }
        let slot = WORKER_SLOT.try_with(|s| s.get()).unwrap_or(usize::MAX);
        if slot >= MAX_SLOTS {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let _ = COMPILING.try_with(|c| c.set(false));
        FAULT_ADDR[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the system passes a live context.
        FAULT_RIP[slot].store((*(*info).ContextRecord).Rip, Ordering::Relaxed);
        CRASHED[slot].store(true, Ordering::Release);
        let event = CRASH_EVENT.load(Ordering::Acquire);
        if event != 0 {
            // SAFETY: the event lives as long as the process.
            SetEvent(event as windows_sys::Win32::Foundation::HANDLE);
        }
        loop {
            // SAFETY: a plain sleep.
            Sleep(u32::MAX - 1);
        }
    }
}

/// How long pipelines may be in the making with none created by the driver
/// since its compiler crashed before the run is ended ([`watch`]). The
/// longest compiles seen took 14 s.
const STUCK_AFTER_CRASH: Duration = Duration::from_secs(120);

/// The thread that deals with the workers the compiler crashed under.
///
/// A crashed worker sleeps inside the driver, holding whatever the driver
/// held there: if that is a lock of its own, every later creation waits on
/// it for good and the title stands frozen. So after a crash, pipelines
/// in the making with none created or loaded by the driver for
/// [`STUCK_AFTER_CRASH`] end the run as a host failure: the pipeline is on
/// `warm-bad.txt` already, and the next run passes over it.
fn watch() {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let created = || super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed);
    // Since the last crash: when, and the driver's creations then.
    let mut since: Option<(Instant, u64)> = None;
    loop {
        let event = CRASH_EVENT.load(Ordering::Acquire);
        let wait = if since.is_some() { 5_000 } else { INFINITE };
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, wait) };
        for slot in 0..MAX_SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                lost(slot);
                since = Some((Instant::now(), created()));
            }
        }
        if let Some((at, then)) = since {
            // Disarmed only by the driver creating or loading a pipeline
            // again: `lost` already took the crashed worker out of the busy
            // count, so nothing in the making right after a crash says
            // nothing about the driver's state. While nothing is in the
            // making the clock restarts, so a later compile that never
            // returns (the crash left a driver lock held) still ends the run.
            if created() != then {
                since = None;
            } else if making_now() == 0 {
                since = Some((Instant::now(), then));
            } else if at.elapsed() >= STUCK_AFTER_CRASH {
                crate::host::fail(format_args!(
                    "pipelines: none created in {} s since the driver's compiler crashed, with {} in the making: \
                     the driver is stuck where the crash left it. The pipeline it crashed on is in warm-bad.txt, \
                     and the next run passes over it (larp #208; LARP_COMPILER_GUARD=0: not caught)",
                    STUCK_AFTER_CRASH.as_secs(),
                    making_now()
                ));
            }
        }
    }
}

/// The worker at `slot` is gone with the pipeline it was making.
fn lost(slot: usize) {
    let job = {
        let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.get_mut(slot).and_then(Option::take)
    };
    let Some(ActiveJob { pipeline: p, index, steady }) = job else {
        return;
    };
    GUARD_CAUGHT.fetch_add(1, Ordering::Relaxed);
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        rip = format_args!("{:#x}", FAULT_RIP[slot].load(Ordering::Relaxed)),
        address = format_args!("{:#x}", FAULT_ADDR[slot].load(Ordering::Relaxed)),
        "the driver's compiler crashed making a pipeline: it is left out, the worker is replaced (larp #208; LARP_COMPILER_GUARD=0: not caught)"
    );
    if amd_host() && CRASH_CAP.swap(AMD_SAFE_WORKERS, Ordering::Relaxed) > AMD_SAFE_WORKERS {
        // Fewer compiles side by side from here on, and from the start of later runs on this driver.
        record_amd_parallel_crash();
        tracing::warn!(
            "host pipeline workers: AMD compiler crashed under parallel load; at most {AMD_SAFE_WORKERS} from now on, \
             and on later runs with this driver ({AMD_CRASH_FILE} beside the pipeline blobs)"
        );
    }
    // Left out for the rest of this run either way.
    let known = bad_keys(|keys| !keys.insert(p.key.clone()));
    if !known
        && let Some(dir) = super::blobs::dir()
    {
        use std::io::Write;
        let path = dir.join(WARM_BAD_FILE);
        let fingerprint = warm_fingerprint();
        // These crashes depend on load and do not hit the same pipelines
        // every run, and a lasting pipeline left out stays broken in every
        // later run: the first crash is only a strike (a comment, which no
        // reader of the file takes as an entry); a second crash of the same
        // pipeline under the same fingerprint, in a later run, lists it.
        let listed = std::fs::read_to_string(&path).unwrap_or_default();
        let line = if has_strike(&listed, &p.key, &fingerprint) {
            format_bad_entry(&p.key, &fingerprint, &format!("ended the compiler in two runs: {:?}", p.shaders))
        } else {
            strike_line(&p.key, &fingerprint, &format!("{:?}", p.shaders))
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
    }
    let _ = p.made.set(None);
    std::sync::atomic::fence(Ordering::SeqCst);
    {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
    // The crashed worker never comes back from its compile: drop its busy
    // and worker counts before replacing it, and count its queue slot done.
    BUSY.fetch_sub(1, Ordering::Relaxed);
    WORKERS.fetch_sub(1, Ordering::Relaxed);
    finished();
    // Each crashed worker stays parked with what the driver allocated for
    // its compile (hundreds of MB), so replacements are bounded: past that
    // the run ends, saying so, rather than growing past the worker cap.
    let caught = GUARD_CAUGHT.load(Ordering::Relaxed);
    if caught > MAX_GUARD_REPLACEMENTS {
        crate::host::fail(format_args!(
            "pipelines: the driver's compiler crashed {caught} times in this run; each crash is noted in warm-bad.txt \
             and a pipeline that crashes it in two runs is left out from then on (larp #208; LARP_COMPILER_GUARD=0: \
             not caught)"
        ));
    } else if !leaves(index, steady, holding_input(), CRASH_CAP.load(Ordering::Relaxed))
        && !spawn_worker_slot(index, steady)
    {
        tracing::warn!("no worker to take the place of the one the compiler crashed under");
    }
}

/// Workers [`lost`] replaces in one run before the run is ended.
const MAX_GUARD_REPLACEMENTS: u64 = 4;

/// `LARP_PRELOAD=1` (off unless set): the run only makes the pipelines the
/// list of earlier runs names, then leaves before any input, once the
/// list and the blobs are on disk; the next start finds them all and its
/// hold at the menu is short. `LARP_PRELOAD_FLUSH_S` (default 120): how long
/// it waits at most for the blob writer before leaving.
fn preload_done(made: u64) {
    super::blobs::save_created();
    // The blobs are written by their own thread: until it has none left.
    let limit = Duration::from_secs(flush_limit_s(std::env::var("LARP_PRELOAD_FLUSH_S").ok().as_deref()));
    let began = Instant::now();
    while !flushed(super::blobs::queued_writes(), began.elapsed(), limit) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let not_written = super::blobs::queued_writes();
    tracing::info!(made, blobs_not_written = not_written, "pipelines: preload done, leaving");
    std::process::exit(0);
}

const PRELOAD_FLUSH_S: u64 = 120;

/// Whether `LARP_PRELOAD`'s value asks for a preload run, which leaves
/// before any input: only `1` (or `on`, `true`, `yes`), case and
/// surrounding whitespace ignored. Anything else, empty and `0 ` (cmd
/// keeps the space in `set LARP_PRELOAD=0 && ...`) among them, is a
/// normal run.
fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// `LARP_PRELOAD_FLUSH_S`'s value in seconds, [`PRELOAD_FLUSH_S`] when unset or not a number.
fn flush_limit_s(value: Option<&str>) -> u64 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(PRELOAD_FLUSH_S)
}

/// Whether a preload run leaves: the blob writer has none queued (and had
/// a moment to be handed the last), or `limit` has passed. With a fixed
/// wait of 10 s a run of 12 workers left 5,722 of 74,632 blobs unwritten.
fn flushed(queued: u64, waited: Duration, limit: Duration) -> bool {
    waited >= limit || (queued == 0 && waited >= Duration::from_secs(1).min(limit))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_drawn_pipelines_are_preloaded_by_default_warm_or_cold() {
        use super::{ColdDriver, parse_cold_driver, warms_driver_for};
        assert_eq!(parse_cold_driver(None), ColdDriver::Drawn);
        assert_eq!(parse_cold_driver(Some("")), ColdDriver::Drawn);
        assert_eq!(parse_cold_driver(Some(" OFF ")), ColdDriver::Off);
        assert_eq!(parse_cold_driver(Some("0")), ColdDriver::Off);
        assert_eq!(parse_cold_driver(Some("all")), ColdDriver::All);
        // Drawn: only one drawn before, whether the driver's cache is warm
        // or cold (which is not even looked at).
        assert!(warms_driver_for(ColdDriver::Drawn, false, || panic!("not looked at"), || true));
        assert!(!warms_driver_for(ColdDriver::Drawn, false, || panic!("not looked at"), || false));
        // Never a compute pipeline (made at the start anyway), never with off.
        assert!(!warms_driver_for(ColdDriver::Drawn, true, || true, || true));
        assert!(!warms_driver_for(ColdDriver::Off, false, || true, || true));
        // All: every graphics one while the cache may be cold, the list not
        // even read; the drawn ones when it is warm.
        assert!(warms_driver_for(ColdDriver::All, false, || true, || panic!("not read")));
        assert!(warms_driver_for(ColdDriver::All, false, || false, || true));
        assert!(!warms_driver_for(ColdDriver::All, false, || false, || false));
    }

    #[test]
    fn mesh_pipelines_cycle_on_amd_only() {
        use super::cycles_for;
        // (quad variant, compute, mesh, lasting, amd)
        assert!(cycles_for(false, false, false, false, false), "a plain graphics pipeline, anywhere");
        assert!(cycles_for(false, false, false, false, true));
        assert!(cycles_for(false, false, true, false, true), "a mesh pipeline on AMD");
        assert!(!cycles_for(false, false, true, false, false), "a mesh pipeline elsewhere");
        assert!(!cycles_for(true, false, false, false, true), "a quad mask variant");
        assert!(!cycles_for(false, true, false, false, true), "a compute pipeline");
        assert!(!cycles_for(false, false, true, true, true), "one whose loss lasts");
    }

    #[test]
    fn the_live_set_lets_go_of_the_least_lately_used_down_below_its_cap() {
        use super::victims;
        // At or under the cap: none.
        assert!(victims(&[1, 2, 3], 3, 100).is_empty());
        // Over: down to a 32nd below the cap (64 -> 62), oldest first.
        let used: Vec<u64> = (0..70).rev().collect();
        let out = victims(&used, 64, 1_000);
        assert_eq!(out.len(), 70 - 62);
        let frames: Vec<u64> = out.iter().map(|&i| used[i]).collect();
        assert_eq!(frames, (0..8).collect::<Vec<u64>>());
        // Never one used since `protect_from`: a scene drawing with more
        // than the cap keeps them all.
        let recent = vec![500u64; 70];
        assert!(victims(&recent, 64, 300).is_empty());
        // Only those old enough, even if fewer than needed.
        let mut mixed = vec![500u64; 70];
        mixed[3] = 10;
        mixed[40] = 5;
        assert_eq!(victims(&mixed, 64, 300), vec![40, 3]);
    }

    #[test]
    fn a_live_pipeline_is_let_go_only_unused_and_unasked() {
        use super::Live;
        let live: Live<u32> = Live::new();
        assert!(!live.is_live() && live.get().is_none());
        assert!(!live.put(Box::new(7), 10), "not let go before");
        assert_eq!(live.get(), Some(&7));
        // Used in frame 10: kept while 10 >= protect_from.
        assert!(live.take_unless_used(10, || panic!("kept")).is_none());
        // A thread asking for it keeps it too.
        {
            let _asking = live.ask();
            assert!(live.take_unless_used(11, || panic!("asked for")).is_none());
        }
        let mut ran = false;
        let gone = live.take_unless_used(11, || ran = true);
        assert!(ran && gone.as_deref() == Some(&7));
        assert!(!live.is_live() && live.get().is_none());
        // Made again: said so.
        assert!(live.put(Box::new(8), 20));
        live.used_in(25);
        assert!(live.take_unless_used(25, || {}).is_none());
        assert!(live.take_unless_used(26, || {}).is_some());
        // Live when dropped: freed with it.
        live.put(Box::new(9), 30);
    }

    #[test]
    fn a_pause_menu_is_not_play_and_play_is() {
        use super::{PlayClock, plays};
        // As logged (2026-12-16): the pause menu 10 to 81 draws a frame, play
        // 500 to 12,750.
        assert!(!plays(81, 0) && !plays(10, 7_000));
        assert!(plays(5_000, 7_000) && plays(500, 7_000) && plays(200, 0));
        let mut clock = PlayClock::default();
        let start = clock.tick(0, 0);
        let played = clock.tick(600, 600 * 7_000);
        assert_eq!(played - start, 600, "ten seconds of play");
        let paused = clock.tick(1_800, 600 * 7_000 + 1_200 * 40);
        assert_eq!(paused, played, "a pause adds no frames of play");
        assert_eq!(clock.tick(2_400, 600 * 7_000 + 1_200 * 40 + 600 * 6_000) - paused, 600);
    }

    #[test]
    fn the_cap_never_rises_above_its_ceiling_and_falls_when_calm() {
        use super::next_cap;
        let mut calm = 0;
        // 93% came back at the ceiling: it stays there, never above.
        assert_eq!(next_cap(1_500, 1_500, 933, 871, 1_450, &mut calm, false), 1_500);
        // Calm and well under the cap in use: a tenth less after two minutes.
        assert_eq!(next_cap(1_500, 1_500, 0, 0, 800, &mut calm, false), 1_500);
        assert_eq!(calm, 1);
        assert_eq!(next_cap(1_500, 1_500, 0, 0, 800, &mut calm, false), 1_350);
        assert_eq!(calm, 0);
        // Not below half the ceiling.
        calm = 1;
        assert_eq!(next_cap(800, 1_500, 0, 0, 100, &mut calm, false), 750);
        // Busy calm (most of the cap in use): stays, and the count starts over.
        calm = 1;
        assert_eq!(next_cap(1_350, 1_500, 0, 0, 1_200, &mut calm, false), 1_350);
        assert_eq!(calm, 0);
        // Lowered, then half or more come back: up again, a quarter at a
        // time, to the ceiling and no further.
        assert_eq!(next_cap(1_000, 1_500, 200, 150, 990, &mut calm, false), 1_250);
        assert_eq!(next_cap(1_250, 1_500, 200, 150, 1_240, &mut calm, false), 1_500);
        // Few let go: no evidence either way.
        assert_eq!(next_cap(1_000, 1_500, 20, 20, 990, &mut calm, false), 1_000);
        // Windows commit low: the lowest at once.
        assert_eq!(next_cap(1_500, 1_500, 0, 0, 1_400, &mut calm, true), 750);
    }

    #[test]
    fn a_let_go_pipeline_is_a_return_once_and_one_made_ahead_unused_is_counted() {
        use super::{AHEAD_UNUSED, Live};
        use std::sync::atomic::Ordering;
        let live: Live<u32> = Live::new();
        assert!(!live.returned.load(Ordering::Relaxed));
        live.put(Box::new(1), 10);
        assert!(live.take_unless_used(11, || {}).is_some());
        assert!(live.returned.load(Ordering::Relaxed), "let go: its next ask is a return");
        assert!(live.returned.swap(false, Ordering::Relaxed) && !live.returned.load(Ordering::Relaxed));
        // Made ahead and let go undrawn.
        let unused = AHEAD_UNUSED.load(Ordering::Relaxed);
        live.ahead.store(true, Ordering::Relaxed);
        live.put(Box::new(2), 20);
        assert!(live.take_unless_used(21, || {}).is_some());
        assert!(AHEAD_UNUSED.load(Ordering::Relaxed) > unused);
        assert!(!live.ahead.load(Ordering::Relaxed));
    }

    #[test]
    fn what_is_let_go_is_freed_only_long_after_and_with_no_thread_in_ready() {
        use super::{GRAVE_FRAMES, GRAVE_TIME, may_free};
        let long = GRAVE_TIME;
        assert!(may_free(100, long, 100 + GRAVE_FRAMES, 0));
        assert!(!may_free(100, long, 100 + GRAVE_FRAMES - 1, 0), "too few frames");
        assert!(!may_free(100, long - Duration::from_millis(1), 100 + GRAVE_FRAMES, 0), "too soon");
        assert!(!may_free(100, long, 100 + GRAVE_FRAMES, 1), "a thread is waiting in ready");
        // A frame count that went back (a new origin) frees nothing early.
        assert!(!may_free(100, long, 50, 0));
    }

    #[test]
    fn a_draw_reads_a_live_pipeline_while_another_thread_lets_it_go() {
        use super::Live;
        use std::sync::Arc;
        let live: Arc<Live<Vec<u8>>> = Arc::new(Live::new());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let drawer = {
            let (live, stop) = (live.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    if let Some(p) = live.get() {
                        assert!(p.iter().all(|&b| b == 0xAB));
                    }
                }
            })
        };
        // What is let go is laid aside, as `cycle` lays it aside for `reap`,
        // until the drawer is done.
        let mut grave = Vec::new();
        for frame in 1..2_000u64 {
            live.put(Box::new(vec![0xAB; 256]), frame);
            grave.extend(live.take_unless_used(frame + 1, || {}));
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        drawer.join().unwrap();
        assert_eq!(grave.len(), 1_999);
    }

    use super::*;

    #[test]
    fn startup_skip_requires_a_published_nonempty_list() {
        assert!(!should_skip_cached_startup_wait(false, true, 1));
        assert!(!should_skip_cached_startup_wait(true, false, 1));
        assert!(!should_skip_cached_startup_wait(true, true, 0));
        assert!(should_skip_cached_startup_wait(true, true, 1));
    }

    #[test]
    fn listed_count_is_published_before_queue_completion() {
        let count = AtomicU64::new(0);
        let queued = AtomicBool::new(false);
        publish_listed_queue(42, &count, &queued);
        assert!(queued.load(Ordering::Acquire));
        assert_eq!(count.load(Ordering::Relaxed), 42);
    }

    #[test]
    fn parse_startup_wait_disabled_handles_opt_out_values() {
        assert!(!parse_startup_wait_disabled(None));
        assert!(!parse_startup_wait_disabled(Some("")));
        assert!(!parse_startup_wait_disabled(Some("1")));
        assert!(!parse_startup_wait_disabled(Some("true")));
        assert!(parse_startup_wait_disabled(Some("0")));
        assert!(parse_startup_wait_disabled(Some(" off ")));
        assert!(parse_startup_wait_disabled(Some("FALSE")));
        assert!(parse_startup_wait_disabled(Some("no")));
    }

    #[test]
    fn the_world_load_marks_at_most_its_cap_and_none_when_commit_is_low() {
        assert!(world_load_may_mark(0, false));
        assert!(world_load_may_mark(WORLD_LOAD_MAX - 1, false));
        assert!(!world_load_may_mark(WORLD_LOAD_MAX, false));
        assert!(!world_load_may_mark(0, true));
    }


    #[test]
    fn a_warmed_pipeline_is_queued_again_only_for_the_world_load() {
        assert!(!queue_skips_warmed(false, false));
        assert!(!queue_skips_warmed(false, true));
        assert!(queue_skips_warmed(true, false));
        assert!(!queue_skips_warmed(true, true));
    }


    #[test]
    fn world_load_window_needs_the_detour_and_closes() {
        let ended = 10_000;
        // Open: detour placed, hold over, phases not built, within the window.
        assert!(in_world_load(true, false, false, ended, ended + 5_000));
        // No detour (no hook for this build, or not placed): never opens.
        assert!(!in_world_load(false, false, false, ended, ended + 5_000));
        // Still at the menu's hold, or the hold never ended.
        assert!(!in_world_load(true, true, false, ended, ended + 5_000));
        assert!(!in_world_load(true, false, false, 0, 5_000));
        // The render phases are built: closed.
        assert!(!in_world_load(true, false, true, ended, ended + 5_000));
        // Past the time limit: closed.
        assert!(in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS - 1));
        assert!(!in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS));
    }


    #[test]
    fn keep_world_load_is_off_unless_one() {
        assert!(!parse_keep_world_load(None));
        assert!(parse_keep_world_load(Some("1")));
        assert!(parse_keep_world_load(Some(" 1 ")));
        assert!(!parse_keep_world_load(Some("")));
        assert!(!parse_keep_world_load(Some("junk")));
        assert!(!parse_keep_world_load(Some("0")));
        assert!(!parse_keep_world_load(Some(" 0 ")));
    }

    #[test]
    fn progress_distinguishes_cache_skips_from_new_creations() {
        use larp_core::i18n::{display_width, text};
        let warm = CacheCounts { loaded: 2000, skipped: 80000, new: 0 };
        for counts in [
            CacheCounts::default(),
            CacheCounts { skipped: 100, ..Default::default() },
            warm,
            CacheCounts { loaded: 100, skipped: 1900, new: 58000 },
        ] {
            let panel = progress_panel(51000, 82000, counts, 0);
            assert_eq!(panel.rows[0].spans[0].text, text("overlay.preparing_pipelines"));
            assert_eq!(panel.rows[0].spans[1].text, "51000 / 82000");
            let detail = &panel.rows[1].spans[0].text;
            assert!(detail.contains(&format!("{} {}", text("overlay.pipelines_loaded"), counts.loaded)));
            assert!(detail.contains(&format!("{} {}", text("overlay.pipelines_skipped"), counts.skipped)));
            assert!(detail.ends_with(&format!("{} {}", text("overlay.pipelines_new"), counts.new)));
            assert!(display_width(detail) <= usize::from(panel.columns));
        }
        assert_eq!(warm.since(warm), CacheCounts::default());
        let next = CacheCounts { new: 3, ..warm };
        assert_eq!(next.since(warm), CacheCounts { new: 3, ..Default::default() });
    }

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit { used: 60 << 30, limit: 64 << 30 };
        assert_eq!(commit.headroom(), 4 << 30);
        let over_limit = SystemCommit { used: 65 << 30, ..commit };
        assert_eq!(over_limit.headroom(), 0);
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let base = Arc::new(Pending::new(Vec::new(), None));
        let quad = Pending::quad_of(&base);
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        // `set LARP_PRELOAD=0 && larp ...` in cmd keeps the space before `&&`.
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), Some(Duration::from_millis(DEFAULT_PIPELINE_WAIT_MS)));
        assert_eq!(parse_wait_budget(Some("")), Some(Duration::from_millis(DEFAULT_PIPELINE_WAIT_MS)));
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("off")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn warm_bad_list_expires_with_fingerprint_and_skips_comments() {
        let k_stale = "a".repeat(32);
        let k_warm = "b".repeat(32);
        let k_no_reason = "c".repeat(32);
        let k_tab = "d".repeat(32);
        let k_fp_first = "e".repeat(32);
        let k_legacy = "f".repeat(32);
        let k_bare = "1".repeat(32);
        let k_bad_tag = "2".repeat(32);

        let warm_line = format_bad_entry(&k_warm, "8899aabbccddeeff", "hung for 180 s");
        assert_eq!(warm_line.split(' ').next(), Some(k_warm.as_str()));
        let stale_line = format_bad_entry(&k_stale, "0011223344556677", "exit code: 0xc0000005");
        let no_reason_line = format_bad_entry(&k_no_reason, "8899aabbccddeeff", "");
        assert_eq!(no_reason_line, format!("{k_no_reason} fp=8899aabbccddeeff"));

        let text = format!(
            "\n   \n# comment\n   # indented comment\n\
             {stale_line}\n\
             {warm_line}\n\
             {no_reason_line}\n\
             \t{k_tab}\tfp=8899aabbccddeeff\tended the compiler\n\
             8899aabbccddeeff {k_fp_first} legacy fp-first\n\
             {k_legacy} legacy crash\n\
             {k_bare}\n\
             manual-skip-key reason\n\
             {k_bad_tag} fp=nothex reason\n"
        );

        assert_eq!(
            parse_bad_keys(&text, "8899aabbccddeeff"),
            HashSet::from([
                k_warm,
                k_no_reason,
                k_tab,
                k_fp_first,
                k_legacy.clone(),
                k_bare.clone(),
                "manual-skip-key".to_owned(),
                k_bad_tag.clone(),
            ])
        );
        assert_eq!(
            parse_bad_keys(&text, "0011223344556677"),
            HashSet::from([
                k_stale,
                k_legacy.clone(),
                k_bare.clone(),
                "manual-skip-key".to_owned(),
                k_bad_tag.clone(),
            ])
        );
        assert_eq!(
            parse_bad_keys(&text, "ffffffffffffffff"),
            HashSet::from([k_legacy, k_bare, "manual-skip-key".to_owned(), k_bad_tag,])
        );
    }

    #[test]
    fn warm_fingerprint_is_stable_and_versioned() {
        let a = warm_fingerprint();
        let b = warm_fingerprint();
        assert_eq!(a.len(), 16);
        assert!(is_hex(&a, 16));
        assert_eq!(a, b);
    }

    #[test]
    fn default_workers_are_one_for_each_processor_up_to_the_most() {
        assert_eq!(default_workers_for(24), 24);
        assert_eq!(default_workers_for(20), 20);
        assert_eq!(default_workers_for(12), 12);
        assert_eq!(default_workers_for(32), 32);
        assert_eq!(default_workers_for(64), 32);
        assert_eq!(default_workers_for(128), 32);
        const { assert!(MOST_WORKERS <= BOOSTABLE && MOST_WORKERS * 2 <= MAX_SLOTS) };
        // Never fewer than 2.
        assert_eq!(default_workers_for(1), 2);
    }

    fn pending(stage: &'static str, name: &str, bytes: usize) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: vec![0; bytes].into(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| queue.pop(0)).map(|p| p.shaders[0].hash.clone()).collect()
    }

    #[test]
    fn queue_makes_asked_first_then_compute_then_graphics() {
        let mut queue = Queue::new();
        let [v1, c1, v2, c2] =
            [pending("vertex", "v1", 10), pending("compute", "c1", 10), pending("vertex", "v2", 10), pending("compute", "c2", 10)];
        for p in [&v1, &c1, &v2, &c2] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        // Queued again changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&v1, QUEUED), None);
        assert_eq!(queue.push(&v2, REQUESTED), Some(false));
        assert_eq!(drained(&mut queue), ["v2", "c1", "c2", "v1"]);
        assert_eq!(v1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn queue_passes_over_one_a_title_thread_claimed() {
        let mut queue = Queue::new();
        let [a, b] = [pending("compute", "a", 2), pending("compute", "b", 1)];
        queue.push(&a, QUEUED);
        queue.push(&b, QUEUED);
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue), ["b"]);
    }

    #[test]
    fn rdna4_is_told_by_the_adapter_name() {
        assert!(is_rdna4_name("AMD Radeon RX 9070 XT"));
        assert!(is_rdna4_name("AMD Radeon RX 9060 XT"));
        assert!(is_rdna4_name("Radeon RX9070"));
        assert!(is_rdna4_name("AMD Radeon AI PRO R9700"));
        assert!(!is_rdna4_name("AMD Radeon RX 6900 XT"));
        assert!(!is_rdna4_name("AMD Radeon RX 7900 XTX"));
        assert!(!is_rdna4_name("AMD Radeon RX 580"));
        assert!(!is_rdna4_name("AMD Radeon(TM) Graphics"));
        assert!(!is_rdna4_name("NVIDIA GeForce RTX 4090"));
    }

    #[test]
    fn workers_use_every_core_unless_asked_for_the_lesser_cores() {
        assert!(all_cores_for(false));
        // LARP_WORKER_PLACEMENT=always: the lesser cores throughout.
        assert!(!all_cores_for(true));
    }

    #[test]
    fn workers_past_the_crash_cap_leave_at_once() {
        // No crash: only the hold's extra workers leave, once the hold ends.
        assert!(!leaves(10, 9, true, usize::MAX));
        assert!(leaves(10, 9, false, usize::MAX));
        assert!(!leaves(3, 9, false, usize::MAX));
        // After an AMD compiler crash: every numbered worker past the cap leaves, held or not.
        assert!(leaves(8, 12, true, AMD_SAFE_WORKERS));
        assert!(!leaves(7, 12, true, AMD_SAFE_WORKERS));
    }

    #[test]
    fn hold_priority_switch_parses() {
        assert!(parse_raise_in_hold(Some("normal")));
        assert!(parse_raise_in_hold(Some(" 1 ")));
        assert!(!parse_raise_in_hold(Some("Below")));
        assert!(!parse_raise_in_hold(Some(" 0 ")));
        // The default is below normal on every host: `normal` is opt-in only.
        // Literals, not `RAISE_IN_HOLD_DEFAULT`, so flipping the default fails.
        assert!(!parse_raise_in_hold(None));
        assert!(!parse_raise_in_hold(Some("")));
        assert!(!parse_raise_in_hold(Some("other")));
        assert!(!raised_now(true, parse_raise_in_hold(None)));
    }

    #[test]
    fn the_hold_has_the_same_workers_as_play_and_extra_ones_leave_after() {
        for logical in [1, 4, 12, 20, 24, 32, 128] {
            assert_eq!(hold_workers_for(logical), default_workers_for(logical), "{logical}");
        }
        // Workers 0..9 stay; 9..12 leave once the hold is over, not before.
        assert!(!leaves(8, 9, false, usize::MAX));
        assert!(!leaves(9, 9, true, usize::MAX));
        assert!(leaves(9, 9, false, usize::MAX));
        assert!(leaves(11, 9, false, usize::MAX));
    }

    #[test]
    fn a_preload_run_leaves_when_the_writer_has_none_queued_or_at_its_limit() {
        let s = Duration::from_secs;
        assert!(!flushed(5, s(0), s(120)));
        assert!(!flushed(5, s(119), s(120)));
        assert!(flushed(5, s(120), s(120)));
        // Not in its first second: the last blobs may not be queued yet.
        assert!(!flushed(0, Duration::from_millis(500), s(120)));
        assert!(flushed(0, s(1), s(120)));
        assert!(flushed(0, s(0), s(0)));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn workers_are_raised_only_while_the_title_is_held_and_only_if_asked() {
        assert!(raised_now(true, true));
        assert!(!raised_now(false, true));
        assert!(!raised_now(true, false));
        assert!(!raised_now(false, false));
    }

    #[test]
    fn drawn_pipeline_residency_defaults_on_with_opt_out_and_commit_guard() {
        assert!(parse_keep_drawn_pipelines(None));
        assert!(parse_keep_drawn_pipelines(Some("")));
        assert!(parse_keep_drawn_pipelines(Some("1")));
        assert!(parse_keep_drawn_pipelines(Some("on")));
        assert!(!parse_keep_drawn_pipelines(Some("0")));
        assert!(!parse_keep_drawn_pipelines(Some("off")));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE")));
        assert!(!parse_keep_drawn_pipelines(Some(" no ")));
        assert_eq!(parse_keep_drawn_pipelines_limit(None), DEFAULT_KEEP_DRAWN_PIPELINES);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some("")), DEFAULT_KEEP_DRAWN_PIPELINES);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some("1")), usize::MAX);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some("0")), 0);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some("off")), 0);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some("1500")), 1500);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some(" 1000 ")), 1000);
        assert_eq!(parse_keep_drawn_pipelines_limit(Some("2")), 2);

        assert!(drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));
    }
    #[test]
    fn quad_mask_variants_skip_wait_budget_and_same_frame_retries_skip_in_flight() {
        let b = Some(Duration::from_millis(8));
        // Unset budget always keeps the default path.
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for is_mesh in [false, true] {
                    for dropped_frame in [u64::MAX, 10, 11] {
                        assert_eq!(
                            budgeted_wait(lasting, is_quad, is_mesh, dropped_frame, 11, None),
                            BudgetedWait::DefaultPath
                        );
                    }
                }
            }
        }
        // Lasting pipelines always keep the default wait path.
        for is_quad in [false, true] {
            for is_mesh in [false, true] {
                for dropped_frame in [u64::MAX, 10, 11] {
                    assert_eq!(
                        budgeted_wait(true, is_quad, is_mesh, dropped_frame, 11, b),
                        BudgetedWait::DefaultPath
                    );
                }
            }
        }
        // Non-lasting quad_mask variants skip spending wait budget immediately (#1277).
        for is_mesh in [false, true] {
            assert_eq!(budgeted_wait(false, true, is_mesh, u64::MAX, 10, b), BudgetedWait::SkipQuadVariant);
            assert_eq!(budgeted_wait(false, true, is_mesh, 10, 10, b), BudgetedWait::SkipQuadVariant);
            assert_eq!(budgeted_wait(false, true, is_mesh, 10, 11, b), BudgetedWait::SkipQuadVariant);
        }
        // Normal non-mesh graphics pipelines spend budget on first miss, skip repeats
        // in the same frame (and 1-frame stale reads across ORIGIN), and fall back to
        // DefaultPath on strictly later frames to preserve Issue #335 protection.
        assert_eq!(
            budgeted_wait(false, false, false, u64::MAX, 10, b),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait(false, false, false, 10, 10, b), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, false, 11, 10, b), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, false, 10, 11, b), BudgetedWait::DefaultPath);
    }

    #[test]
    fn mesh_pipelines_skip_in_flight_across_frames_while_non_mesh_and_lasting_wait() {
        let b = Some(Duration::from_millis(8));
        // Mesh PSOs still get the initial budgeted wait on first miss so fast mesh
        // pipelines complete in-frame with zero pop-in.
        assert_eq!(
            budgeted_wait(false, false, true, u64::MAX, 10, b),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        // Once dropped, in-flight mesh PSOs stay non-blocking on the same frame and
        // subsequent frames (0 us) instead of blocking or re-burning the frame budget.
        assert_eq!(budgeted_wait(false, false, true, 10, 10, b), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, true, 10, 11, b), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, true, 10, 25, b), BudgetedWait::SkipInFlight);
        // Non-mesh graphics pipelines still fall back to DefaultPath on later frames (#335).
        assert_eq!(budgeted_wait(false, false, false, 10, 11, b), BudgetedWait::DefaultPath);
        // Lasting pipelines and unset budget always use DefaultPath even if mesh.
        assert_eq!(budgeted_wait(true, false, true, 10, 11, b), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(false, false, true, 10, 11, None), BudgetedWait::DefaultPath);
    }

    #[test]
    fn pending_is_mesh_classifies_mesh_and_quad_variants() {
        let mk_shader = |stage: &'static str, hash: &str| {
            Arc::new(Shader {
                stage,
                hash: hash.to_owned(),
                container: Default::default(),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
            })
        };
        let mesh_ps = Arc::new(Pending::new(vec![mk_shader("mesh", "m1"), mk_shader("pixel", "p1")], None));
        let mesh_only = pending("mesh", "m_only", 0);
        let mesh_quad = Pending::quad_of(&mesh_ps);
        let vs_ps = Arc::new(Pending::new(vec![mk_shader("vertex", "v1"), mk_shader("pixel", "p2")], None));
        let vs_quad = Pending::quad_of(&vs_ps);
        let compute = pending("compute", "c1", 0);

        assert!(mesh_ps.is_mesh());
        assert!(mesh_only.is_mesh());
        assert!(mesh_quad.is_mesh());
        assert!(!vs_ps.is_mesh());
        assert!(!vs_quad.is_mesh());
        assert!(!compute.is_mesh());
    }

    #[test]
    fn dropped_frame_state_transitions_across_same_and_next_frame() {
        let b = Some(Duration::from_millis(8));

        // 1. A pipeline that finishes within its budgeted wait keeps `dropped_frame == u64::MAX`.
        let fast = pending("vertex", "v_fast", 0);
        let mut waited = 0usize;
        assert_eq!(
            run_budgeted_wait(
                fast.lasting(),
                fast.base.is_some(),
                fast.is_mesh(),
                &fast.dropped_frame,
                10,
                b,
                |_| waited += 1,
                || true,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(waited, 1);
        assert_eq!(fast.dropped_frame.load(Ordering::Acquire), u64::MAX);

        // 2. Non-mesh graphics: first miss on frame 10 records `10`, concurrent `fetch_min`
        //    preserves `10`, same-frame repeat returns `SkipInFlight`, next frame escalates
        //    to `DefaultPath` (#335).
        let slow_gfx = pending("vertex", "v_slow", 0);
        let mut gfx_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                slow_gfx.lasting(),
                slow_gfx.base.is_some(),
                slow_gfx.is_mesh(),
                &slow_gfx.dropped_frame,
                10,
                b,
                |_| gfx_waits += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(gfx_waits, 1);
        assert_eq!(slow_gfx.dropped_frame.load(Ordering::Acquire), 10);

        record_budget_miss(&slow_gfx.dropped_frame, 11);
        assert_eq!(slow_gfx.dropped_frame.load(Ordering::Acquire), 10);

        assert_eq!(
            run_budgeted_wait(
                slow_gfx.lasting(),
                slow_gfx.base.is_some(),
                slow_gfx.is_mesh(),
                &slow_gfx.dropped_frame,
                10,
                b,
                |_| gfx_waits += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(gfx_waits, 1);

        assert_eq!(
            run_budgeted_wait(
                slow_gfx.lasting(),
                slow_gfx.base.is_some(),
                slow_gfx.is_mesh(),
                &slow_gfx.dropped_frame,
                11,
                b,
                |_| gfx_waits += 1,
                || false,
            ),
            BudgetedWait::DefaultPath
        );
        assert_eq!(gfx_waits, 1);

        // 3. Mesh pipeline: first miss on frame 10 records `10`, then stays `SkipInFlight`
        //    on frame 10, frame 11, and later frames without re-entering `wait_fn`.
        let slow_mesh = pending("mesh", "m_slow", 0);
        let mut mesh_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                slow_mesh.lasting(),
                slow_mesh.base.is_some(),
                slow_mesh.is_mesh(),
                &slow_mesh.dropped_frame,
                10,
                b,
                |_| mesh_waits += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(mesh_waits, 1);
        assert_eq!(slow_mesh.dropped_frame.load(Ordering::Acquire), 10);

        for frame in [10, 11, 25] {
            assert_eq!(
                run_budgeted_wait(
                    slow_mesh.lasting(),
                    slow_mesh.base.is_some(),
                    slow_mesh.is_mesh(),
                    &slow_mesh.dropped_frame,
                    frame,
                    b,
                    |_| mesh_waits += 1,
                    || false,
                ),
                BudgetedWait::SkipInFlight
            );
        }
        assert_eq!(mesh_waits, 1);

        // 4. Lasting pipeline stays `DefaultPath` on frame 10 without recording `dropped_frame`.
        let lasting = pending("compute", "c_lasting", 0);
        let mut lasting_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                lasting.lasting(),
                lasting.base.is_some(),
                lasting.is_mesh(),
                &lasting.dropped_frame,
                10,
                b,
                |_| lasting_waits += 1,
                || false,
            ),
            BudgetedWait::DefaultPath
        );
        assert_eq!(lasting_waits, 0);
        assert_eq!(lasting.dropped_frame.load(Ordering::Acquire), u64::MAX);
    }

    #[test]
    fn out_of_order_budget_misses_preserve_earliest_frame() {
        let b = Some(Duration::from_millis(8));
        let gfx = pending("vertex", "v_race", 0);

        // Thread B finishes first at frame 11 across an `ORIGIN` boundary, then
        // Thread A (which entered earlier at frame 10) finishes and records 10.
        record_budget_miss(&gfx.dropped_frame, 11);
        assert_eq!(gfx.dropped_frame.load(Ordering::Acquire), 11);
        record_budget_miss(&gfx.dropped_frame, 10);
        assert_eq!(gfx.dropped_frame.load(Ordering::Acquire), 10);

        // Non-mesh graphics on frame 11 must now observe `11 > 10` and escalate
        // to `DefaultPath` (#335) rather than skipping an extra frame.
        let mut gfx_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                gfx.lasting(),
                gfx.base.is_some(),
                gfx.is_mesh(),
                &gfx.dropped_frame,
                11,
                b,
                |_| gfx_waits += 1,
                || false,
            ),
            BudgetedWait::DefaultPath
        );
        assert_eq!(gfx_waits, 0);

        // Mesh pipelines also converge to the earliest missed frame `10`, while
        // still taking `SkipInFlight` on frame 11 while workers finish.
        let mesh = pending("mesh", "m_race", 0);
        record_budget_miss(&mesh.dropped_frame, 11);
        record_budget_miss(&mesh.dropped_frame, 10);
        assert_eq!(mesh.dropped_frame.load(Ordering::Acquire), 10);
        let mut mesh_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                mesh.lasting(),
                mesh.base.is_some(),
                mesh.is_mesh(),
                &mesh.dropped_frame,
                11,
                b,
                |_| mesh_waits += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(mesh_waits, 0);
    }

    #[test]
    fn peek_returns_none_without_side_effects_on_cold_pipeline() {
        let p = pending("vertex", "v_cold", 0);
        assert!(peek(&p).is_none());
        assert_eq!(p.asked.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert_eq!(p.dropped_frame.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn frame_budget_exhausts_within_frame_and_resets_next_frame() {
        let spent = Mutex::new((u64::MAX, Duration::ZERO));
        let budget = Duration::from_millis(8);
        let mut ran = 0usize;

        // First caller sleeps past the budget, exhausting frame 100.
        run_with_frame_budget(&spent, budget, 100, |left| {
            assert_eq!(left, budget);
            ran += 1;
            std::thread::sleep(Duration::from_millis(12));
        });
        assert_eq!(ran, 1);

        // Second caller in the same frame sees zero remaining budget and skips closure.
        run_with_frame_budget(&spent, budget, 100, |_| {
            ran += 1;
        });
        assert_eq!(ran, 1);

        // Concurrent caller while budget is held by another thread also skips immediately.
        {
            let mut guard = spent.lock().unwrap();
            *guard = (101, budget);
        }
        run_with_frame_budget(&spent, budget, 101, |_| {
            ran += 1;
        });
        assert_eq!(ran, 1);

        // Next frame resets the shared budget cleanly.
        run_with_frame_budget(&spent, budget, 102, |left| {
            assert_eq!(left, budget);
            ran += 1;
        });
        assert_eq!(ran, 2);
    }

    #[test]
    fn parse_quad_prewarm_is_on_only_for_one() {
        assert!(!parse_quad_prewarm(None));
        assert!(!parse_quad_prewarm(Some("")));
        assert!(!parse_quad_prewarm(Some("0")));
        assert!(!parse_quad_prewarm(Some("true")));
        assert!(!parse_quad_prewarm(Some("11")));
        assert!(parse_quad_prewarm(Some("1")));
        assert!(parse_quad_prewarm(Some(" 1 ")));
    }


    #[test]
    fn a_first_compiler_crash_is_a_strike_that_leaves_nothing_out() {
        let key = "0123456789abcdef0123456789abcdef";
        let fp = "8899aabbccddeeff";
        let strike = strike_line(key, fp, "[\"aa\", \"bb\"]");
        // A strike alone quarantines nothing, for this reader and older ones.
        assert!(parse_bad_keys(&strike, fp).is_empty());
        assert!(has_strike(&strike, key, fp));
        // Another fingerprint or key: not the same strike.
        assert!(!has_strike(&strike, key, "0011223344556677"));
        assert!(!has_strike(&strike, "ffffffffffffffffffffffffffffffff", fp));
        // The second crash's entry, with the strike before it, lists the key.
        let both = format!("{strike}\n{}\n", format_bad_entry(key, fp, "ended the compiler in two runs"));
        assert_eq!(parse_bad_keys(&both, fp), HashSet::from([key.to_owned()]));
    }


    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false));
        // Low Windows commit headroom pauses their retention, as the drawn pipelines'.
        assert!(!keeps_quad_variant(true, true));
        assert!(!keeps_quad_variant(false, false));
        assert!(!keeps_quad_variant(false, true));
    }


    #[test]
    fn blocked_time_counts_the_whole_wait_past_the_frame_budget() {
        // A title thread making a pipeline itself does not stop at `left`:
        // the counter keeps the compile past the budget, which the clamped
        // value used for the give-back would drop.
        static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
        let before = BLOCKED_US.load(Ordering::Relaxed);
        run_with_frame_budget(&SPENT, Duration::from_millis(2), 42, |left| {
            assert!(left <= Duration::from_millis(2));
            std::thread::sleep(Duration::from_millis(20));
        });
        let added = BLOCKED_US.load(Ordering::Relaxed).saturating_sub(before);
        assert!(added >= 10_000, "only {added} us of a >=20 ms wait counted");
    }


    #[test]
    fn boost_targets_only_a_worker_making_a_pipeline_not_yet_made() {
        // No worker (queued, or a title thread makes it).
        assert_eq!(boost_target(0, false), None);
        assert_eq!(boost_target(1, false), Some(0));
        assert_eq!(boost_target(BOOSTABLE as u32, false), Some(BOOSTABLE - 1));
        // Made already: nothing to wait for.
        assert_eq!(boost_target(3, true), None);
        // Past the handles kept: left at its own priority.
        assert_eq!(boost_target(BOOSTABLE as u32 + 1, false), None);
        assert_eq!(boost_target(u32::MAX, false), None);
    }


    /// One worker's lock and mark ([`PRIORITY_LOCKS`], [`BOOSTED`]).
    fn priority_slot() -> (Mutex<()>, AtomicU8) {
        (Mutex::new(()), AtomicU8::new(BOOST_NONE))
    }


    /// Runs `f` on another thread while `lock` is held here: what it
    /// returned, or `None` if it waited for the lock (5 s).
    fn without_lock<T: Send>(lock: &Mutex<()>, f: impl FnOnce() -> T + Send) -> Option<T> {
        let held = lock.lock().unwrap();
        std::thread::scope(|s| {
            let (sent, got) = std::sync::mpsc::channel();
            s.spawn(move || {
                let _ = sent.send(f());
            });
            let got = got.recv_timeout(Duration::from_secs(5)).ok();
            drop(held);
            got
        })
    }


    #[test]
    fn boost_is_raised_once_and_only_the_worker_sets_itself_back() {
        let (lock, mark) = priority_slot();
        // Not raised, and at the priority it knows: the worker keeps it,
        // without taking its lock.
        assert_eq!(without_lock(&lock, || after_made(&lock, &mark, Some(false))), Some(Some(false)));
        let kept = without_lock(&lock, || set_own_priority(&lock, &mark, Some(false), false, |_| panic!("kept")));
        assert_eq!(kept, Some(Some(false)));
        // The first waiter raises it; later ones find it marked, and leave
        // it without taking the lock.
        let mut raises = 0;
        assert!(raise_marked(&lock, &mark, || true, || {
            raises += 1;
            true
        }));
        assert_eq!(raises, 1);
        let later = without_lock(&lock, || raise_marked(&lock, &mark, || true, || panic!("raised already")));
        assert_eq!(later, Some(false));
        // Raised: the worker does not set itself back over it...
        assert_eq!(set_own_priority(&lock, &mark, None, false, |_| panic!("raised by a waiter")), None);
        // ...until done with the pipeline: forgotten, so set again before
        // the next, and only once.
        assert_eq!(after_made(&lock, &mark, Some(false)), None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        assert_eq!(after_made(&lock, &mark, Some(false)), Some(false));
        let mut set = Vec::new();
        assert_eq!(set_own_priority(&lock, &mark, None, false, |normal| set.push(normal)), Some(false));
        assert_eq!(set, [false]);
        // A raise that fails (the thread is gone) leaves it unmarked.
        assert!(!raise_marked(&lock, &mark, || true, || false));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
    }


    /// Each place the worker's finishing can fall around a waiter's raise:
    /// the raise is made at most once (`raise` is `FnOnce`), never retried,
    /// and never left on a worker that no longer knows it is raised.
    #[test]
    fn a_raise_never_retries_or_outlasts_the_pipeline_it_was_for() {
        let id = worker_id(0);
        let still = |maker: &AtomicU32| boost_target(maker.load(Ordering::SeqCst), false) == Some(0);

        // Finished before the waiter took the lock: no raise, no mark.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        drop(Making::new(&maker, id));
        assert!(!raise_marked(&lock, &mark, || still(&maker), || panic!("no raise for a pipeline given up")));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // Finished between the waiter's mark and its look: the worker sees
        // the mark and waits for the lock; the look sees the pipeline given
        // up, so no raise, and the mark is taken back before the worker
        // gets the lock. The worker keeps the priority it knows.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(
                &lock,
                &mark,
                || {
                    assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING, "checking before the look");
                    assert!(lock.try_lock().is_err(), "looked at under the lock");
                    drop(Making::new(&maker, id));
                    worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                    still(&maker)
                },
                || panic!("no raise for a pipeline given up"),
            );
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after), (false, Some(false)));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // Finished during the raise: the worker waits for the lock, then
        // clears the mark and forgets its priority, so it sets itself back
        // before its next pipeline. Raised once.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let mut raises = 0;
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(&lock, &mark, || still(&maker), || {
                raises += 1;
                drop(Making::new(&maker, id));
                worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                true
            });
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after, raises), (true, None, 1));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // The worker setting itself below normal for a pipeline while a
        // waiter raises it for that pipeline: whichever takes the lock
        // first, it ends raised and marked.
        for worker_first in [true, false] {
            let (lock, mark) = priority_slot();
            let normal = AtomicBool::new(true);
            let set = |n: bool| normal.store(n, Ordering::SeqCst);
            let raise = || {
                normal.store(true, Ordering::SeqCst);
                true
            };
            let raised = if worker_first {
                let raised = set_own_priority(&lock, &mark, None, false, set);
                assert!(raise_marked(&lock, &mark, || true, raise));
                raised
            } else {
                assert!(raise_marked(&lock, &mark, || true, raise));
                set_own_priority(&lock, &mark, None, false, set)
            };
            assert!(
                normal.load(Ordering::SeqCst) && mark.load(Ordering::SeqCst) == BOOST_RAISED,
                "worker_first={worker_first}"
            );
            // Set back after that pipeline.
            assert_eq!(after_made(&lock, &mark, raised), None);
            assert_eq!(set_own_priority(&lock, &mark, None, false, set), Some(false));
            assert!(!normal.load(Ordering::SeqCst));
        }
    }


    /// A stale waiter provisionally checking a finished pipeline must not make
    /// a concurrent live waiter (or `boost_on_pop`) skip raising the worker for
    /// its new pipeline on the lock-free fast path.
    #[test]
    fn a_stale_waiter_checking_does_not_skip_a_live_waiter() {
        let (lock, mark) = priority_slot();
        let raises = AtomicU64::new(0);
        let (in_check_tx, in_check_rx) = std::sync::mpsc::channel();
        let (live_entered_tx, live_entered_rx) = std::sync::mpsc::channel();
        let (live_done_tx, live_done_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (stale_did, live_did) = std::thread::scope(|s| {
            let (lock, mark, raises) = (&lock, &mark, &raises);
            let stale = s.spawn(move || {
                raise_marked(
                    lock,
                    mark,
                    || {
                        in_check_tx.send(()).unwrap();
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        false
                    },
                    || panic!("stale waiter must not raise"),
                )
            });
            in_check_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING);
            let live = s.spawn(move || {
                live_entered_tx.send(()).unwrap();
                let did = raise_marked(
                    lock,
                    mark,
                    || true,
                    || {
                        raises.fetch_add(1, Ordering::SeqCst);
                        true
                    },
                );
                let _ = live_done_tx.send(did);
                did
            });
            live_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            // While `stale` holds `lock` with `mark == BOOST_CHECKING`, `live` must wait on
            // `lock` rather than returning `false` on the lock-free fast path.
            assert_eq!(
                live_done_rx.recv_timeout(Duration::from_millis(30)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                "live waiter returned early while stale waiter held BOOST_CHECKING"
            );
            release_tx.send(()).unwrap();
            let live_did = live_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(live.join().unwrap(), live_did);
            (stale.join().unwrap(), live_did)
        });
        assert!(!stale_did);
        assert!(live_did, "live waiter must raise once stale waiter rolls back");
        assert_eq!(raises.load(Ordering::SeqCst), 1);
    }


    /// A worker making pipelines one after another against a waiter that
    /// raises it all the time: while it makes one, it is marked or at the
    /// priority it knows (a raise it does not know of would be kept for
    /// good); and once nothing raises it, it is back below normal.
    #[test]
    fn raises_and_set_backs_on_one_worker_never_leave_it_raised() {
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(0);
        let normal = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let raises = AtomicU64::new(0);
        let started = std::sync::Barrier::new(2);
        let id = worker_id(0);
        let raised = std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                started.wait();
                while !stop.load(Ordering::SeqCst) {
                    let target = || boost_target(maker.load(Ordering::SeqCst), false);
                    if target() == Some(0)
                        && raise_marked(&lock, &mark, || target() == Some(0), || {
                            normal.store(true, Ordering::SeqCst);
                            true
                        })
                    {
                        raises.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
            started.wait();
            let mut raised = None;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut iter = 0u32;
            while iter < 20_000 || (raises.load(Ordering::Relaxed) == 0 && Instant::now() < deadline) {
                maker.store(id, Ordering::Release);
                raised = set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
                {
                    let _making = Making::new(&maker, id);
                    if iter >= 20_000 && raises.load(Ordering::Relaxed) == 0 {
                        std::thread::yield_now();
                    }
                    let _held = lock.lock().unwrap();
                    assert!(
                        mark.load(Ordering::SeqCst) == BOOST_RAISED || raised == Some(normal.load(Ordering::SeqCst)),
                        "raised without the worker knowing it"
                    );
                }
                raised = after_made(&lock, &mark, raised);
                iter += 1;
            }
            stop.store(true, Ordering::SeqCst);
            waiter.join().unwrap();
            assert!(raises.load(Ordering::Relaxed) > 0, "the waiter raised it at least once");
            raised
        });
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE, "no mark outlasts the last pipeline");
        set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
        assert!(!normal.load(Ordering::SeqCst), "back below normal");
    }


    /// A waiter that looked at the maker of the pipeline it waits for, but
    /// takes the worker's lock only after that worker finished it or gave
    /// it up to another: it leaves the worker as it is.
    #[test]
    fn a_waiter_leaves_a_worker_that_finished_or_gave_up_its_pipeline() {
        let locks = [const { Mutex::new(()) }; 4];
        let marks = [const { AtomicU8::new(BOOST_NONE) }; 4];
        for switched in [false, true] {
            let p = pending("pixel", "awaited", 0);
            p.maker.store(worker_id(2), Ordering::Release);
            let raised = Mutex::new(Vec::new());
            let did = std::thread::scope(|s| {
                let held = locks[2].lock().unwrap();
                let waiter = s.spawn(|| {
                    boost_maker_in(&p, &locks, &marks, |i| {
                        raised.lock().unwrap().push(i);
                        true
                    })
                });
                // Time for the waiter to look and wait for the lock; one that
                // looks later finds the same and leaves worker 2 as well.
                std::thread::sleep(Duration::from_millis(20));
                if switched {
                    // Released unasked, asked for and taken by worker 3
                    // before worker 2's guard drops.
                    let _making = Making::new(&p.maker, worker_id(2));
                    p.maker.store(worker_id(3), Ordering::Release);
                } else {
                    let _ = p.made.set(None);
                    drop(Making::new(&p.maker, worker_id(2)));
                }
                drop(held);
                waiter.join().unwrap()
            });
            let raised = raised.into_inner().unwrap();
            assert_eq!(marks[2].load(Ordering::SeqCst), BOOST_NONE, "switched={switched}: worker 2 not raised");
            // A waiter that looked after the switch raises worker 3, which makes `p` now.
            assert!(raised.iter().all(|&i| switched && i == 3), "switched={switched}: {raised:?}");
            assert_eq!(did, !raised.is_empty());
            assert_eq!(p.maker.load(Ordering::Acquire), if switched { worker_id(3) } else { 0 });
            marks.iter().for_each(|m| m.store(BOOST_NONE, Ordering::SeqCst));
        }
        // Made before the first look: nothing to raise.
        let p = pending("pixel", "made", 0);
        p.maker.store(worker_id(1), Ordering::Release);
        let _ = p.made.set(None);
        assert!(!boost_maker_in(&p, &locks, &marks, |_| panic!("made already")));
        // Past the slots: never raised.
        let past = pending("pixel", "past the slots", 0);
        past.maker.store(worker_id(9), Ordering::Release);
        assert!(!boost_maker_in(&past, &locks, &marks, |_| panic!("no slot, no raise")));
    }


    /// A pipeline a draw asked for while it was still queued: a thread that
    /// waited for it from then (`wait_budgeted`, [`until_made`]) found no
    /// maker to raise, and might not wake again before it is made. The
    /// worker that takes it raises itself, once; the waiter then leaves it.
    #[test]
    fn a_worker_raises_itself_for_a_pipeline_asked_for_before_it_took_it() {
        let locks = [const { Mutex::new(()) }; 4];
        let boosted = [const { AtomicU8::new(BOOST_NONE) }; 4];
        let mut queue = Queue::new();
        let [asked, unasked] = [pending("pixel", "asked", 0), pending("vertex", "unasked", 0)];
        // As `ready` does: the ask is marked, then the pipeline queued.
        asked.asked.store(7, Ordering::Relaxed);
        assert_eq!(queue.push(&unasked, QUEUED), Some(true));
        assert_eq!(queue.push(&asked, REQUESTED), Some(true));
        // A waiter now finds no maker.
        assert_eq!(boost_target(asked.maker.load(Ordering::Acquire), false), None);

        let first = queue.pop(2).unwrap();
        assert!(Arc::ptr_eq(&first, &asked));
        let mut raises = 0;
        assert!(
            boost_on_pop(&locks[2], &boosted[2], &first, || {
                raises += 1;
                true
            }),
            "raised at the pop"
        );
        assert_eq!(raises, 1);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_RAISED);
        // The waiter's next look finds it raised already, and leaves it.
        assert_eq!(boost_target(first.maker.load(Ordering::Acquire), false), Some(2));
        assert!(!boost_maker_in(&first, &locks, &boosted, |_| panic!("raised already")));
        // Set back after it, as after a waiter's raise.
        assert_eq!(after_made(&locks[2], &boosted[2], Some(false)), None);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_NONE);

        // One nothing asked for keeps the worker where it is.
        let second = queue.pop(1).unwrap();
        assert!(Arc::ptr_eq(&second, &unasked));
        assert!(!boost_on_pop(&locks[1], &boosted[1], &second, || panic!("not asked for")));
        assert_eq!(boosted[1].load(Ordering::SeqCst), BOOST_NONE);
    }


    /// The warm manifest passes a pipeline over for its blob (`warming`
    /// decided while nothing had asked for it); a draw that asks before it is
    /// released makes the release refuse, and the pipeline is made, not left
    /// unmade for the draw waiting for it.
    #[test]
    fn a_pipeline_the_manifest_passes_over_is_made_if_a_draw_asks_meanwhile() {
        let p = pending("pixel", "warm", 0);
        let warming = p.needs_blob_only(false);
        assert!(warming);
        let skip = super::super::manifest::warm_decision(super::super::manifest::Mode::On, warming, true, true)
            == super::super::manifest::Warm::Skip;
        assert!(skip);
        // A draw asks after the decision ([`ready`]).
        p.asked.store(3, Ordering::Relaxed);
        let made = warm_or_make(
            skip,
            || panic!("passed over undescribed"),
            || p.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        assert!(!p.warmed.load(Ordering::Relaxed), "not released");

        // Nothing asked: released, nothing made.
        let q = pending("pixel", "warm unasked", 0);
        let made = warm_or_make(true, || panic!("undescribed"), || q.release_if_unasked(false), || -> Option<&str> {
            panic!("not made")
        });
        assert_eq!(made, None);
        assert!(q.warmed.load(Ordering::Relaxed));
        assert_eq!(q.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        // Passed over for its blob on disk without the manifest: the same.
        let r = pending("pixel", "on disk", 0);
        let made = warm_or_make(
            false,
            || {
                r.asked.store(4, Ordering::Relaxed);
                (None, true)
            },
            || r.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        // Made or refused without being passed over: as described.
        assert_eq!(warm_or_make(false, || (Some(1), false), || panic!("no release"), || panic!("no remake")), Some(Some(1)));
        assert_eq!(warm_or_make(false, || (None::<u8>, false), || panic!("no release"), || panic!("no remake")), Some(None));
    }


    /// A pipeline passed over counts as passed over (and as skipped by the
    /// manifest, if it was) only once released: refused because a draw asked
    /// meanwhile, it is made after all and counted by neither.
    #[test]
    fn a_pipeline_passed_over_is_counted_only_once_released() {
        for (skip, released, expected) in [
            (true, true, (true, true)),
            (false, true, (true, false)),
            (true, false, (false, false)),
            (false, false, (false, false)),
        ] {
            assert_eq!(passed_over_counted(skip, released), expected, "skip={skip} released={released}");
        }
        // Refused, then made: `warm_or_make` returns what it made, so
        // `Pending::make` never reaches the count.
        let p = pending("pixel", "refused then made", 0);
        p.asked.store(1, Ordering::Relaxed);
        assert_eq!(warm_or_make(true, || panic!("undescribed"), || p.release_if_unasked(false), || Some(1)), Some(Some(1)));
    }


    /// One kept resident (the world's load, `LARP_KEEP_WORLD_LOAD`, or any
    /// other reason) is not made only for its blob, so the manifest never
    /// passes it over unless the commit guard clears retention.
    #[test]
    fn a_kept_pipeline_is_never_passed_over_by_the_manifest() {
        use super::super::manifest::{Mode, Warm, warm_decision};
        let p = pending("pixel", "world load", 0);
        p.world.store(true, Ordering::Relaxed);
        let kept = kept_under_commit_guard(p.world.load(Ordering::Relaxed), false);
        assert!(!p.needs_blob_only(kept));
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            assert_eq!(warm_decision(mode, p.needs_blob_only(kept), true, true), Warm::Normal, "{mode:?}");
        }
        let under_pressure = kept_under_commit_guard(p.world.load(Ordering::Relaxed), true);
        assert!(p.needs_blob_only(under_pressure));
        assert_eq!(warm_decision(Mode::On, p.needs_blob_only(under_pressure), true, true), Warm::Skip);
    }


    #[test]
    fn a_popped_pipeline_names_its_worker_until_it_is_done() {
        let mut queue = Queue::new();
        let [v, c] = [pending("vertex", "v", 0), pending("compute", "c", 0)];
        for p in [&v, &c] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
        let first = queue.pop(3).unwrap();
        assert!(Arc::ptr_eq(&first, &c));
        assert_eq!(c.maker.load(Ordering::Acquire), 4);
        assert_eq!(boost_target(c.maker.load(Ordering::Acquire), false), Some(3));
        {
            let _making = Making::new(&c.maker, worker_id(3));
        }
        assert_eq!(c.maker.load(Ordering::Acquire), 0);
        // Cleared on a panic out of `make` too.
        let second = queue.pop(0).unwrap();
        assert_eq!(second.maker.load(Ordering::Acquire), worker_id(0));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _making = Making::new(&second.maker, worker_id(0));
            panic!("make failed");
        }));
        assert!(unwound.is_err());
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
    }


    /// A worker that released its pipeline unasked ([`Pending::release_if_unasked`])
    /// can see it asked for, queued and taken by another worker before its
    /// own guard drops: the guard leaves the new worker's id, so a thread
    /// waiting for the pipeline raises the worker that makes it.
    #[test]
    fn a_departing_worker_clears_only_its_own_maker() {
        let mut queue = Queue::new();
        let p = pending("pixel", "released and taken again", 0);
        assert_eq!(queue.push(&p, QUEUED), Some(true));
        let taken = queue.pop(2).unwrap();
        {
            let _making = Making::new(&taken.maker, worker_id(2));
            assert!(taken.release_if_unasked(false));
            taken.asked.store(5, Ordering::Relaxed);
            assert_eq!(queue.push(&taken, REQUESTED), Some(true));
            let again = queue.pop(5).unwrap();
            assert!(Arc::ptr_eq(&again, &taken));
        }
        assert_eq!(taken.maker.load(Ordering::Acquire), worker_id(5), "the successor's id is kept");
        assert_eq!(boost_target(taken.maker.load(Ordering::Acquire), false), Some(5));
        // The successor's own guard clears it.
        drop(Making::new(&taken.maker, worker_id(5)));
        assert_eq!(taken.maker.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod leave_out_tests {
    use super::{heat_haze_kept, heat_haze_left_out_of, left_out_of_preparation, parse_leave_out};

    #[test]
    fn prepare_leaves_out_what_the_run_leaves_out() {
        // The heat-haze pass is left out by default (no LARP_HEAT_HAZE in tests), in any case.
        assert!(left_out_of_preparation("731a39171b568298"));
        assert!(left_out_of_preparation("731A39171B568298"));
        // Any other program's pipeline is compiled; the card is not asked about it.
        assert!(!left_out_of_preparation("0123456789abcdef"));
    }

    #[test]
    fn the_heat_haze_pass_is_left_out_unless_kept() {
        let haze = ["0123456789abcdef", "731A39171B568298"];
        let other = ["0123456789abcdef", "cad3ecfdcdcf2a7d"];
        assert!(heat_haze_left_out_of(false, haze.into_iter()), "any stage, any case");
        assert!(!heat_haze_left_out_of(true, haze.into_iter()), "LARP_HEAT_HAZE=1 keeps it");
        assert!(!heat_haze_left_out_of(false, other.into_iter()), "other pipelines are made");
        for on in ["1", " on ", "TRUE", "yes"] {
            assert!(heat_haze_kept(Some(on)), "{on:?}");
        }
        for off in ["0", "", "off", "2"] {
            assert!(!heat_haze_kept(Some(off)), "{off:?}");
        }
        assert!(!heat_haze_kept(None), "left out by default");
    }


    #[test]
    fn parses_prefixed_and_unprefixed_hashes_case_insensitively() {
        let (hashes, invalid) = parse_leave_out(Some(
            " 0xC10E7D95D8266D2A, 0X43FC2AF1F70920F1, c10e7d95d8266d2a, ",
        ));
        assert_eq!(hashes, [
            "c10e7d95d8266d2a",
            "43fc2af1f70920f1",
        ]);
        assert!(invalid.is_empty());
    }


    #[test]
    fn reports_non_hash_tokens_and_ignores_empty_entries() {
        let (hashes, invalid) = parse_leave_out(Some(" , all,not-a-hash,0x,1234, "));
        assert!(hashes.is_empty());
        assert_eq!(invalid, ["all", "not-a-hash", "0x", "1234"]);
        assert_eq!(parse_leave_out(None), (Vec::new(), Vec::new()));
        assert_eq!(parse_leave_out(Some(" , ")), (Vec::new(), Vec::new()));
    }
}

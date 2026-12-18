//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. The screen effects the screen effect
//! options leave out of a program are part of its key too, and only of the
//! keys of the programs they change ([`postfx_key`]). Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use larp_pipeline::{Cache, CacheKey, Converter};
use larp_shader::emit::{HostShader, StaticSampler, Strips, UserData};
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// The entries of a program's translation and of its quad mask variant: the converters' names.
const SHADER_ENTRY: &str = "shader.dxil";
const QUAD_ENTRY: &str = "shader-quad-mask.dxil";
/// The converters' version, part of every key. Version 1 did not distinguish translations
/// made for 32-lane hosts.
const VERSION: u32 = 2;

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`larp_shader::SOURCES`: the code of the core sources `larp_shader::sources` names, without
/// comments, doc comments and tests; the rules by hash and the scoped subsystems are not among
/// them, each program's key takes what of them applies to it, [`cached`]), of this file's code
/// likewise (the entries' encoding, `LARP_SHADER_CACHE_SOURCE` from `build.rs`),
/// and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes, and every
/// `LARP_` switch a translation reads, `larp_shader::SWITCHES`).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        for source in [larp_shader::SOURCES, env!("LARP_SHADER_CACHE_SOURCE")] {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then), whether AMD BVH atomic fences are active, and the
        // switches whose default differs under Wine (`LARP_LOOP_EXIT`,
        // `LARP_JOIN_EDGES`): their names in `SWITCHES` below see only what
        // the environment says. And the NVIDIA float forms (`LARP_HOST_FLOAT`),
        // which are 0 on any other host.
        // And the host's narrowest wave: a group that fits in it is one wave (the passes'
        // uniformity), so a card that runs narrower waves (Intel Arc) never reuses another's.
        hash.update(&larp_shader::emit::host_min_wave_for_key().to_le_bytes());
        hash.update(&[
            u8::from(larp_shader::emit::host_uses_wave32()),
            u8::from(larp_shader::emit::bvh_fences_enabled()),
            u8::from(larp_shader::emit::heap_first_lane_enabled()),
            u8::from(larp_shader::emit::coherent_views_enabled()),
            u8::from(larp_shader::emit::loop_exit()),
            u8::from(larp_shader::emit::join_edges()),
        ]);
        // And the programs whose heap indices are marked non-uniform: their default list
        // depends on the host (RDNA 2), not only on LARP_HEAP_NONUNIFORM.
        for program in larp_shader::emit::heap_nonuniform_programs() {
            hash.update(&program.to_le_bytes());
        }
        hash.update(&larp_shader::emit::host_float_bits().to_le_bytes());
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        for name in larp_shader::SWITCHES {
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        // And `LARP_NO_LIVE_QUADS` as it comes out on this host, an AMD card's default
        // included (the host device is made by now, as for the fences above): nothing when
        // it takes no program, so the keys of other hosts stay as they were.
        if let Some(value) = larp_shader::emit::no_live_quads_key() {
            hash.update(b"LARP_NO_LIVE_QUADS=");
            hash.update(value.as_bytes());
            hash.update(&[0]);
        }
        // And `LARP_KILLS_GO_ON` likewise: which of those programs have every lane go on past
        // the kill (an AMD card's default); nothing with `0` or on a host it takes none on.
        if let Some(value) = larp_shader::emit::kills_go_on_key() {
            hash.update(b"LARP_KILLS_GO_ON=");
            hash.update(value.as_bytes());
            hash.update(&[0]);
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, SHADER_ENTRY, translate)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, QUAD_ENTRY, translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    // The screen effects left out of this program ([`postfx_strips`]): set around the
    // translation itself, so every way to it (a cache miss, the retry of an entry that does
    // not read back, no cache) on whatever thread asks for it (a pipeline worker, the prewarm
    // of earlier runs' pipelines, a title thread) translates with them; and part of the key
    // of this program's entry alone ([`postfx_key`]).
    let strips = postfx_strips(container);
    let translate = |c: &[u8]| larp_shader::emit::with_postfx_strips(strips, || translate(c));
    let out = match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            larp_shader::emit::host_uses_wave32(),
            larp_shader::emit::differs_by_diagnostics(container),
            &postfx_key(larp_shader::emit::rules_for(container), strips),
            container,
            translate,
        ),
        None => translate(container),
    };
    if strips.any() {
        stripped(container, id, strips, &out);
    }
    out
}

/// Whether each screen effect is kept, as the settings asked ([`ask_depth_of_field`],
/// [`ask_vignette`], [`ask_dark_edges`]); kept unless asked otherwise.
static KEEP_DEPTH_OF_FIELD: AtomicBool = AtomicBool::new(true);
static KEEP_VIGNETTE: AtomicBool = AtomicBool::new(true);
static KEEP_DARK_EDGES: AtomicBool = AtomicBool::new(true);

/// The screen effects left out, as they were asked at the first translation ([`postfx_asked`]).
static ASKED: OnceLock<Strips> = OnceLock::new();

/// Keeps the title's depth of field (`kept`) or leaves it out of the programs that work out a
/// circle of confusion (the `F10` `depth_of_field` row, `LARP_DEPTH_OF_FIELD`). Given by
/// `larp_hle::settings` when it loads, before the title runs: read once, at the first
/// translation, so a later ask changes nothing until the next start.
pub fn ask_depth_of_field(kept: bool) {
    ask(&KEEP_DEPTH_OF_FIELD, kept, "depth_of_field", |s| s.dof);
}

/// Keeps the vignette of the title's final composite (`kept`) or leaves it out (the `F10`
/// `vignette` row, `LARP_VIGNETTE`); as [`ask_depth_of_field`].
pub fn ask_vignette(kept: bool) {
    ask(&KEEP_VIGNETTE, kept, "vignette", |s| s.vignette);
}

/// Keeps the screen gradient behind the dark screen edges (`kept`) or leaves it out of the
/// composite and of the local-exposure grid together (the `F10` `dark_edges` row,
/// `LARP_DARK_EDGES`); as [`ask_depth_of_field`].
pub fn ask_dark_edges(kept: bool) {
    ask(&KEEP_DARK_EDGES, kept, "dark_edges", |s| s.gradient);
}

fn ask(keep: &AtomicBool, kept: bool, row: &str, left_out: fn(Strips) -> bool) {
    keep.store(kept, Ordering::Relaxed);
    if let Some(&asked) = ASKED.get()
        && left_out(asked) == kept
    {
        tracing::warn!(
            row,
            kept,
            "screen effects: asked after the first translation, it takes effect at the next start"
        );
    }
}

/// The strips for the screen effects kept or not.
fn strips_of(depth_of_field: bool, vignette: bool, dark_edges: bool) -> Strips {
    Strips { vignette: !vignette, gradient: !dark_edges, dof: !depth_of_field }
}

/// The screen effects left out, read once at the first translation (the settings ask before
/// the title runs, [`ask_depth_of_field`]) and said then when any is. Ported from Darner's
/// `darner-gpu` `shader_cache` (GPL-3.0-or-later, release v2026.12.04.01). The translator reads
/// none of them, so they are not in `larp_shader::SWITCHES`: only the programs they change get
/// keys of their own ([`postfx_key`]).
fn postfx_asked() -> Strips {
    *ASKED.get_or_init(|| {
        let asked = strips_of(
            KEEP_DEPTH_OF_FIELD.load(Ordering::Relaxed),
            KEEP_VIGNETTE.load(Ordering::Relaxed),
            KEEP_DARK_EDGES.load(Ordering::Relaxed),
        );
        if asked.any() {
            tracing::info!(
                depth_of_field = !asked.dof,
                vignette = !asked.vignette,
                dark_edges = !asked.gradient,
                "screen effects left out (F10 depth_of_field / vignette / dark_edges, \
                 LARP_DEPTH_OF_FIELD / LARP_VIGNETTE / LARP_DARK_EDGES = 0): the programs they \
                 change are translated without them"
            );
        }
        asked
    })
}

/// What the translations of this run are keyed by: the translator and its settings ([`build`])
/// and the screen effects left out ([`postfx_asked`]). `larp prepare` holds its work done for
/// as long as these stay the same.
pub(crate) fn preparation_key() -> String {
    let asked = postfx_asked();
    format!(
        "translator={} postfx={}{}{}",
        blake3::Hash::from(*build()).to_hex(),
        u8::from(asked.dof),
        u8::from(asked.vignette),
        u8::from(asked.gradient)
    )
}

/// Which of the screen effects asked to be left out ([`postfx_asked`]) change the program of
/// `container` (`larp_shader::emit::postfx_strips_for`: only a program of exactly the shape
/// looked for); none when none is asked, without a look at the container.
pub(crate) fn postfx_strips(container: &[u8]) -> Strips {
    let asked = postfx_asked();
    if !asked.any() {
        return Strips::default();
    }
    larp_shader::emit::postfx_strips_for(container, asked)
}

/// The key part of a program's rules by hash (`larp_shader::emit::rules_for`), with the screen
/// effects left out of it: `rules` unchanged when none is, so every other program keeps its
/// entry, whatever the options; else a digest of its own for each set of them, so a
/// translation is never served to a run that leaves out other effects.
fn postfx_key(rules: [u8; 32], strips: Strips) -> [u8; 32] {
    if !strips.any() {
        return rules;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(&rules);
    hasher.update(b"postfx strips");
    hasher.update(&[u8::from(strips.vignette), u8::from(strips.gradient), u8::from(strips.dof)]);
    *hasher.finalize().as_bytes()
}

/// Says that a program was given out with screen effects left out: a warning when it does not
/// translate without them.
fn stripped(container: &[u8], id: &'static str, strips: Strips, out: &Result<HostShader, String>) {
    let hash = blake3::hash(container).to_hex();
    let hash = &hash[..16];
    match out {
        Err(e) => tracing::warn!(
            hash,
            entry = id,
            ?strips,
            error = %e,
            "screen effects left out: the program does not translate without them"
        ),
        Ok(_) => tracing::debug!(hash, entry = id, ?strips, "screen effects left out of this program"),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        VERSION
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = larp_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// What an entry's key is made of ([`KEYED`] bytes, then the container): the one making of it,
/// for the lookup ([`cached`]) and for the prune's list of live entries ([`entry_key`]) alike.
fn key_input(build: &[u8; 32], wave32: bool, diagnostics: bool, rules: &[u8; 32], container: &[u8]) -> Vec<u8> {
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    input
}

/// A converter that only names an entry: its key, as [`Translate`] of the same name makes it.
struct KeyOf(&'static str);

impl Converter for KeyOf {
    fn id(&self) -> &'static str {
        self.0
    }
    fn version(&self) -> u32 {
        VERSION
    }
    fn convert(&self, _input: &[u8]) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("only names an entry")
    }
}

/// The key of the entry `id` ([`SHADER_ENTRY`], [`QUAD_ENTRY`]) of `container` as [`cached`]
/// looks it up with these parts.
fn entry_key(id: &'static str, build: &[u8; 32], wave32: bool, diagnostics: bool, rules: &[u8; 32], container: &[u8]) -> CacheKey {
    CacheKey::new(&KeyOf(id), &key_input(build, wave32, diagnostics, rules, container))
}

/// The keys of the entries found in the cache this run ([`cached`]): live, whatever the list
/// of the title's creations says ([`prune_stale`]).
static FOUND: Mutex<Option<HashSet<[u8; 32]>>> = Mutex::new(None);

fn note_found(key: &CacheKey) {
    FOUND.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(*key.as_bytes());
}

fn found(key: &[u8; 32]) -> bool {
    FOUND.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|set| set.contains(key))
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`larp_shader::emit::rules_for`), with the screen
/// effects left out of it ([`postfx_key`]: the digest as it is when none is).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = key_input(build, wave32, diagnostics, rules, container);
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = larp_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                note_found(&CacheKey::new(&converter, &input));
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

/// Days an entry that no run asks for (above all, one of an older build's translator) is left
/// unwritten before it goes, when `LARP_SHADER_CACHE_PRUNE` says none ([`prune_days`]).
const PRUNE_DAYS_DEFAULT: u64 = 2;

/// The wait after the preload before the prune starts: the title loads its world then.
const PRUNE_AFTER: Duration = Duration::from_secs(180);

/// Fewer containers than this in the list of the title's creations and the prune does not
/// run: the game creates some 19,500, and a list cut short must not cost the entries it lacks.
const PRUNE_LISTED_AT_LEAST: usize = 1000;

/// `LARP_SHADER_CACHE_PRUNE`: `0` / `off` / `false` / `no` keep every entry (`None`); a
/// number of days (1 or more) is how long an entry no run asks for is left unwritten before
/// it goes; unset, empty or anything else: [`PRUNE_DAYS_DEFAULT`].
fn prune_days(value: Option<&str>) -> Option<u64> {
    let value = value.map(str::trim).unwrap_or_default();
    if matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    Some(value.parse::<u64>().ok().filter(|&days| days > 0).unwrap_or(PRUNE_DAYS_DEFAULT))
}

/// The key of the entry `id` of `container` for this run's translator, host and screen
/// effects: the key [`translation`] looks it up by.
fn live_key(id: &'static str, build: &[u8; 32], wave32: bool, container: &[u8]) -> [u8; 32] {
    let rules = postfx_key(larp_shader::emit::rules_for(container), postfx_strips(container));
    let diagnostics = larp_shader::emit::differs_by_diagnostics(container);
    *entry_key(id, build, wave32, diagnostics, &rules, container).as_bytes()
}

/// Removes, in the background, the translations no run asks for: every key of an older
/// build's translator (each update that changes the translator leaves a whole set, some
/// 19,500 entries and 0.9 GB), of other settings, of programs gone. Called once every
/// program the title has created is made (`super::pipeline::make`). Live are the entries of
/// every container in the list of the title's creations (`created-shaders.bin`), as this
/// run's translator keys them, a program's translation and its quad mask variant alike, and
/// every entry found this run; of the others, those left unwritten for
/// `LARP_SHADER_CACHE_PRUNE` days ([`prune_days`]) go. An entry a run of another build or
/// setting used within those days stays for that run, and one removed that is asked for
/// after all is only translated again.
///
/// The walk starts [`PRUNE_AFTER`] later, on a thread in Windows' background mode (lowest
/// CPU and disk priority), and says what it removed.
pub(crate) fn prune_stale() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(cache) = CACHE.get().cloned() else { return };
    let Some(days) = prune_days(std::env::var("LARP_SHADER_CACHE_PRUNE").ok().as_deref()) else {
        tracing::info!("shader cache: entries of other builds are kept (LARP_SHADER_CACHE_PRUNE=0)");
        return;
    };
    let spawned = std::thread::Builder::new().name("larp-shader-cache-prune".into()).spawn(move || {
        std::thread::sleep(PRUNE_AFTER);
        // SAFETY: the calling thread's own pseudo handle; background mode only lowers its priorities.
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
            SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
        let began = Instant::now();
        let build = *build();
        let wave32 = larp_shader::emit::host_uses_wave32();
        let mut live = HashSet::new();
        let listed = super::pipeline::created::each_saved_container(|container| {
            for id in [SHADER_ENTRY, QUAD_ENTRY] {
                live.insert(live_key(id, &build, wave32, container));
            }
        });
        let listed = match listed {
            Some(n) if n >= PRUNE_LISTED_AT_LEAST => n,
            other => {
                tracing::info!(
                    listed = other,
                    "shader cache: no entry removed, the list of the title's creations is missing or short"
                );
                return;
            }
        };
        // However many days are asked: before the epoch, nothing is old enough.
        let written_before = SystemTime::now()
            .checked_sub(Duration::from_secs(days.saturating_mul(24 * 60 * 60)))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let done = cache.prune(|key| live.contains(key) || found(key), written_before, || false);
        let mb = |bytes: u64| bytes / (1 << 20);
        tracing::info!(
            removed = done.removed,
            removed_mb = mb(done.removed_bytes),
            kept = done.kept,
            kept_mb = mb(done.kept_bytes),
            not_removed = done.failed,
            live_on_disk = done.live,
            listed,
            days,
            secs = format_args!("{:.1}", began.elapsed().as_secs_f64()),
            "shader cache: entries no run asks for removed (other builds, settings or programs; \
             LARP_SHADER_CACHE_PRUNE=0 keeps them)"
        );
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "shader cache: the prune's thread did not start, every entry is kept");
    }
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stripped_program_gets_a_key_of_its_own() {
        let none = Strips::default();
        // Nothing left out: the key part is the rules' own, as before the strips existed.
        assert_eq!(postfx_key([7; 32], none), [7; 32]);
        assert_eq!(postfx_key([0; 32], none), [0; 32]);
        let keys = [
            postfx_key([7; 32], Strips { vignette: true, ..none }),
            postfx_key([7; 32], Strips { gradient: true, ..none }),
            postfx_key([7; 32], Strips { dof: true, ..none }),
            postfx_key([7; 32], Strips { vignette: true, gradient: true, ..none }),
            postfx_key([7; 32], Strips { vignette: true, gradient: true, dof: true }),
        ];
        for (n, key) in keys.iter().enumerate() {
            assert_ne!(*key, [7; 32]);
            assert!(keys[n + 1..].iter().all(|other| other != key));
        }
        // And of the rules too.
        assert_ne!(postfx_key([8; 32], Strips { vignette: true, ..none }), keys[0]);
    }

    #[test]
    fn each_effect_left_out_is_its_own_strip() {
        let none = Strips::default();
        // Every effect kept, as by default: nothing is left out.
        assert_eq!(strips_of(true, true, true), none);
        assert!(!strips_of(true, true, true).any());
        assert_eq!(strips_of(false, true, true), Strips { dof: true, ..none });
        assert_eq!(strips_of(true, false, true), Strips { vignette: true, ..none });
        assert_eq!(strips_of(true, true, false), Strips { gradient: true, ..none });
        assert_eq!(strips_of(false, false, false), Strips { vignette: true, gradient: true, dof: true });
    }
}

#[cfg(test)]
#[path = "../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-scoped-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let got = cached(&cache, "shader.dxil", &build_digest, true, false, &rules[i], c, |_| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok(stub(tag))
            })
            .expect("cached lookup");
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        misses.load(Ordering::Relaxed)
    };

    // Cold pass: all 4 entries miss.
    assert_eq!(run_pass(&base_rules), 4);
    // Warm pass: all 4 hit on disk.
    assert_eq!(run_pass(&base_rules), 0);

    // Independent change in each scoped bucket invalidates only that 1 entry; 3 remain warm.
    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        // Immediate replay with the mutated rules is 100% warm again.
        assert_eq!(run_pass(&mutated), 0);
    }

    // Aux-only edit leaves both `build_digest` and `rules` unchanged: 0 misses.
    assert_eq!(run_pass(&base_rules), 0);
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}

#[cfg(test)]
#[test]
fn the_prune_switch_reads_off_or_a_number_of_days() {
    for off in ["0", "off", "OFF", "false", "no", " 0 "] {
        assert_eq!(prune_days(Some(off)), None, "{off:?}");
    }
    assert_eq!(prune_days(None), Some(PRUNE_DAYS_DEFAULT));
    assert_eq!(prune_days(Some("")), Some(PRUNE_DAYS_DEFAULT));
    assert_eq!(prune_days(Some("on")), Some(PRUNE_DAYS_DEFAULT));
    assert_eq!(prune_days(Some("7")), Some(7));
    assert_eq!(prune_days(Some(" 30 ")), Some(30));
    assert_eq!(prune_days(Some("-3")), Some(PRUNE_DAYS_DEFAULT));
}

#[cfg(test)]
#[test]
fn the_prunes_key_names_the_entry_a_lookup_writes_and_keeps_it() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-prune-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open prune cache");
    let stub = || HostShader {
        stage: HwStage::Cs,
        dxil: vec![0x44, 0x58, 0x42, 0x43],
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0, 0],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
    };
    let build_digest = [0x5Au8; 32];
    let rules = [0x11u8; 32];
    let (live, stale): (&[u8], &[u8]) = (b"container still listed", b"container of an older build");
    for (container, wave32) in [(live, true), (stale, false)] {
        cached(&cache, SHADER_ENTRY, &build_digest, wave32, false, &rules, container, |_| Ok(stub())).expect("lookup");
    }
    let key = entry_key(SHADER_ENTRY, &build_digest, true, false, &rules, live);
    assert!(cache.path_for(&key).is_file(), "the prune's key names the file the lookup wrote");
    let quad = entry_key(QUAD_ENTRY, &build_digest, true, false, &rules, live);
    assert_ne!(quad, key, "the quad mask variant is an entry of its own");
    assert!(!cache.path_for(&quad).exists());

    // A second lookup is a hit and counts the entry as found this run.
    cached(&cache, SHADER_ENTRY, &build_digest, true, false, &rules, live, |_| panic!("was cached")).expect("hit");
    assert!(found(key.as_bytes()));

    // Everything counts as old here: only the live entry stays.
    let later = SystemTime::now() + Duration::from_secs(60);
    let done = cache.prune(|k| k == key.as_bytes(), later, || false);
    assert_eq!((done.removed, done.kept), (1, 1));
    assert!(cache.path_for(&key).is_file());
    let stale_key = entry_key(SHADER_ENTRY, &build_digest, false, false, &rules, stale);
    assert!(!cache.path_for(&stale_key).exists());
    std::fs::remove_dir_all(dir).expect("remove test prune cache");
}

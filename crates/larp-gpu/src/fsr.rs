//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! The third answer of [`crate::dlss`], DittoSR, is the same path on its
//! own runtime ([`ffx::Library::Ditto`]): a context remembers the runtime
//! that made it, and its queries and dispatches go to that one.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the
//! dispatch and back by a transition of the title's kind
//! ([`crate::barriers::title_transition`]). Not known, the SDK having no
//! backend source: whether the runtime records barriers of its own on what
//! it is handed.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const OUTPUT: usize = 6;
/// The inputs the dispatch cannot do without: colour, depth, motion
/// vectors.
const REQUIRED: [usize; 3] = [0, 1, 2];

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
/// FSR's optional automatic exposure adjustment (`FFX_UPSCALE_ENABLE_AUTO_EXPOSURE`, 0x20).
const AUTO_EXPOSURE: u32 = 1 << 5;

static WITHOUT_AUTO_EXPOSURE: OnceLock<bool> = OnceLock::new();
static PRE_EXPOSURE: OnceLock<Option<f32>> = OnceLock::new();

fn parse_without_auto_exposure(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn without_auto_exposure() -> bool {
    *WITHOUT_AUTO_EXPOSURE.get_or_init(|| {
        let set = std::env::var("LARP_FSR_AUTO_EXPOSURE").ok();
        let off = parse_without_auto_exposure(set.as_deref());
        // KittyGasm's log lines (the launcher's `launch.ps1` sets 0): the play
        // log says whether the switch took.
        let on = |v: &str| matches!(v.to_ascii_lowercase().as_str(), "" | "1" | "on" | "true" | "yes");
        match set.as_deref().map(str::trim) {
            _ if off => tracing::info!("FSR: upscaler auto-exposure disabled (LARP_FSR_AUTO_EXPOSURE=0)"),
            Some(other) if !on(other) => {
                tracing::warn!(value = other, "LARP_FSR_AUTO_EXPOSURE ignored: only 0 turns auto-exposure off");
            }
            _ => {}
        }
        off
    })
}

fn parse_pre_exposure(value: Option<&str>) -> Option<f32> {
    value?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    *PRE_EXPOSURE.get_or_init(|| {
        let set = std::env::var("LARP_FSR_PRE_EXPOSURE").ok();
        let pre = parse_pre_exposure(set.as_deref());
        match (pre, set.as_deref().map(str::trim)) {
            (Some(p), _) => tracing::info!(pre = p, "FSR: pre-exposure override set (LARP_FSR_PRE_EXPOSURE)"),
            (None, Some(v)) if !v.is_empty() => {
                tracing::warn!(value = v, "LARP_FSR_PRE_EXPOSURE ignored: expected finite number > 0");
            }
            _ => {}
        }
        pre
    })
}

/// Each runtime's answer ([`ffx::Library`]), at the first ask.
static PREPARED: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];

/// Makes a runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// it is not used.
pub fn prepare(library: ffx::Library) -> Result<String, String> {
    PREPARED[library as usize]
        .get_or_init(|| {
            let line = ffx::prepare(library)?;
            if ffx::versions(library, ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

/// The runtime can answer: [`prepare`] found it and an upscaler.
pub fn ready(library: ffx::Library) -> bool {
    PREPARED[library as usize].get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: [Mutex<Option<String>>; 2] = [const { Mutex::new(None) }; 2];

/// The version that answers: the one the last context made runs, else the
/// newest the runtime offers (the one it picks).
pub fn version(library: ffx::Library) -> Option<String> {
    let running = RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| {
        if ready(library) { ffx::versions(library, ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1) } else { None }
    })
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// The runtime that made it.
    library: ffx::Library,
    /// Creation key for reuse across title frame resets.
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    title_version: Option<u32>,
    /// Force `reset = 1` on the first dispatch after adopting from cache.
    reset_next: AtomicBool,
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<ffx::Context>,
}

/// 1-slot reusable FidelityFX upscaler runtime cache across frame resets.
static CACHED_RUNTIME: Mutex<Option<Arc<Runtime>>> = Mutex::new(None);

/// Frees any cached FidelityFX upscaler runtime (e.g. when switching to DLSS).
// (Its caller was KittyGasm's DLSS switch; `dlss.rs` is upstream's now, rule 7.)
#[allow(dead_code)]
pub(crate) fn clear_cache() {
    let old = CACHED_RUNTIME.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(old);
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a context the runtime made, used by nothing still to run.
        let result = unsafe { (api.destroy)(context, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, upscaler = self.library.name(), "upscaler: a FidelityFX context could not be destroyed");
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.reset_next.store(true, Relaxed);
            let old = CACHED_RUNTIME.lock().unwrap_or_else(|e| e.into_inner()).replace(rt);
            drop(old);
        }
    }
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "upscaler: the FidelityFX runtime says: {}", text.trim_end());
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(desc: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(library: ffx::Library, desc: *const u8) -> (Context, u32) {
    let _zone = larp_tracy::zone!("upscaler: FidelityFX context");
    let name = library.name();
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "{name}: the title's upscaler context was not made: {why}; its dispatches record nothing and the output \
             keeps what it had"
        );
        (Context { runtime: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api(library) else { return refused("no FidelityFX runtime", ffx::ERROR) };
    let Some(mut backend) = ffx::backend() else { return refused("no host device", ffx::ERROR) };
    let version = title_version(desc);
    // Reuse a cached runtime when the title recreates an identical context on
    // frame reset; drop any mismatched cached runtime before creating a new
    // one to avoid 2x peak VRAM overlap.
    {
        let mut cache = CACHED_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = cache.take() {
            if rt.library == library
                && rt.flags == title.flags
                && rt.max_render == title.max_render
                && rt.max_upscale == title.max_upscale
                && rt.title_version == version
            {
                return (Context { runtime: Some(rt) }, ffx::OK);
            }
            drop(cache);
            drop(rt);
        }
    }
    let mut version_desc = UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
    let requested = std::env::var("LARP_FSR_VERSION").ok();
    let mut override_desc = wanted_version(requested.as_deref(), library == ffx::Library::Amd, crate::amdgen::host())
        .and_then(|want| {
            ffx::versions(library, ffx::CREATE_UPSCALE)
                .into_iter()
                .find(|(_, name)| name == &want || name.starts_with(&format!("{want}.")))
                .map(|(id, name)| {
                    tracing::info!(requested = %want, selected = %name, id = format_args!("{id:#x}"), "FSR: selecting upscaler version (LARP_FSR_VERSION, or the card generation's default)");
                    ffx::OverrideVersion {
                        header: Header::new(ffx::OVERRIDE_VERSION),
                        version_id: id,
                    }
                })
        });
    if version.is_some() {
        if let Some(ref mut ov) = override_desc {
            version_desc.header.next = &mut ov.header;
        }
        backend.header.next = &mut version_desc.header;
    } else if let Some(ref mut ov) = override_desc {
        backend.header.next = &mut ov.header;
    }
    let mut create = CreateUpscale {
        header: Header { kind: ffx::CREATE_UPSCALE, next: &mut backend.header },
        flags: if library == ffx::Library::Amd && without_auto_exposure() {
            title.flags & !AUTO_EXPOSURE
        } else {
            title.flags
        },
        max_render: title.max_render,
        max_upscale: title.max_upscale,
        message: Some(message as Message),
    };
    let mut context: ffx::Context = std::ptr::null_mut();
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the upscaler's FidelityFX context is made");
    // SAFETY: the runtime's call with a chain of our descriptions, alive
    // for the call.
    let result = unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) };
    memory("right after the upscaler's FidelityFX context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(library, &mut context);
    tracing::info!(
        flags = format_args!("{:#x}", create.flags),
        title_flags = format_args!("{:#x}", title.flags),
        auto_exposure = create.flags & AUTO_EXPOSURE != 0,
        pre_exposure = if library == ffx::Library::Amd {
            pre_exposure_override()
        } else {
            None
        },
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        "{name}: the title's upscaler context made"
    );
    *RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()) = running;
    (
        Context {
            runtime: Some(Arc::new(Runtime {
                library,
                flags: title.flags,
                max_render: title.max_render,
                max_upscale: title.max_upscale,
                title_version: version,
                reset_next: AtomicBool::new(false),
                context: Mutex::new(context),
            })),
        },
        ffx::OK,
    )
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api(runtime.library)?;
    // SAFETY: the title's description, its header first.
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut *context, copy.as_mut_ptr().cast()) })
}

/// `FfxApiResourceState` bits as the legacy D3D12 states the runtime's
/// barriers give them (`ffxGetDX12StateFromResourceState`).
/// The upscaler's colour, depth and motion vectors for the network
/// (`crate::nr::before_upscale`), each in the state the title states it
/// in, which the title's barriers left it in where the dispatch stands.
fn neural(title: &DispatchUpscale, ctx_flags: u32, title_list: This) {
    let named = title.resources.map(|r| r.resource as This);
    let mut frame = None;
    crate::list::with_state(title_list, |list, _| {
        let input = |i: usize| {
            crate::dlss::input_resource(list, named[i]).map(|r| crate::nr::Input {
                resource: r.clone(),
                state: legacy_state(title.resources[i].state),
            })
        };
        let Some(colour) = input(0) else { return };
        frame = Some(crate::nr::Upscaled {
            colour,
            depth: input(1),
            motion: input(2),
            // FFX's scale takes the vectors to render pixels (the upscaler then divides by the render
            // size); the network wants screen fractions, so the division happens here.
            motion_scale: normalized_motion_scale(title.vectors_scale, title.render),
            depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
            reset: title.reset != 0,
        });
    });
    if let Some(frame) = frame {
        crate::nr::before_upscale(title_list, frame);
    }
}

/// FFX's motion vector scale over the render size: what takes the title's vectors to fractions of
/// the screen, as DLSSNR's network reads them (FSR divides the same way inside its own constants).
fn normalized_motion_scale(scale: [f32; 2], render: [u32; 2]) -> [f32; 2] {
    let over = |s: f32, n: u32| if n == 0 { s } else { s / n as f32 };
    [over(scale[0], render[0]), over(scale[1], render[1])]
}

fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),   // pixel read
        (1 << 4, 0x800),  // copy source
        (1 << 5, 0x400),  // copy destination
        (1 << 6, 0x200),  // indirect argument
        (1 << 8, 0x4),    // render target
        (1 << 9, 0x10),   // depth attachment
        (1 << 0, 0),      // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

/// Says the title's optional inputs (exposure, reactive, transparency) and
/// pre-exposure at the first dispatch, and again when which it names or
/// which have host copies changes: without auto-exposure and without an
/// exposure of the title's, FSR takes an exposure of 1.
fn say_inputs(title: &DispatchUpscale, runtime: &Runtime, named: impl Fn(usize) -> bool, held: impl Fn(usize) -> bool) {
    static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
    let bits = (3..6).fold(0, |b, i| b | u32::from(named(i)) << (2 * (i - 3)) | u32::from(held(i)) << (2 * (i - 3) + 1));
    if LAST.swap(bits, Relaxed) == bits {
        return;
    }
    let input = |i: usize| match (named(i), held(i)) {
        (false, _) => "none",
        (true, true) => "given",
        (true, false) => "named, no host copy",
    };
    let stripped = runtime.library == ffx::Library::Amd && without_auto_exposure();
    tracing::info!(
        exposure = input(3),
        reactive = input(4),
        transparency = input(5),
        pre_exposure = title.pre_exposure,
        auto_exposure = runtime.flags & AUTO_EXPOSURE != 0 && !stripped,
        "upscaler: the title's optional inputs (said when they change)"
    );
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "upscaler (FidelityFX): a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// What the card's time in a dispatch of `library`'s upscaler goes under
/// (`crate::cardzones`).
pub(crate) fn card_name(library: ffx::Library) -> &'static str {
    match library {
        ffx::Library::Amd => "layer: FSR upscaling",
        ffx::Library::Ditto => "layer: DittoSR upscaling",
    }
}

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let Some(runtime) = ctx.runtime.clone() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    let Some(api) = ffx::api(runtime.library) else { return ffx::ERROR };
    // Neural rendering on the colour first, on the queue between two
    // halves of the list (`crate::nr`): the dispatch records into the second.
    if crate::nr::on() {
        neural(&title, ctx_flags, title_list);
    }
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        // Time the dispatch as its own zone in the `LARP_CARD_TIMES` sums.
        crate::cardzones::own(list, "layer: upscaler (FSR)");
        let named = title.resources.map(|r| r.resource as This);
        // Resolve aliased inputs while their textures can still receive the copy.
        let host: Vec<_> = (0..7)
            .map(|i| match i {
                OUTPUT => crate::dlss::output_resource(list, named[i]),
                _ => crate::dlss::input_resource(list, named[i]),
            })
            .collect();
        say_inputs(&title, &runtime, |i| !named[i].is_null(), |i| host[i].is_some());
        // Each resource stated as the title states it, where that holds
        // the runtime's use; else moved for the dispatch (module comment).
        let needs = |i: usize| if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        let moved: Vec<(usize, u32, u32)> = (0..7)
            .filter(|&i| host[i].is_some() && crate::resource::host_side(named[i]).is_some())
            .filter(|&i| title.resources[i].state & needs(i) == 0)
            .map(|i| (i, legacy_state(title.resources[i].state), legacy_state(needs(i))))
            .collect();
        let before: Vec<_> = moved.iter().map(|&(i, from, to)| (named[i] as usize, u32::MAX, from, to)).collect();
        crate::barriers::title_transitions(list, &before);
        let missing: Vec<usize> = REQUIRED.into_iter().chain([OUTPUT]).filter(|&i| host[i].is_none()).collect();
        let mut result = None;
        let mut denoised_colour: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> = None;
        let mut rr_replaced_upscaler = false;
        if missing.is_empty() {
            // Optional Ray Reconstruction / Ray Regeneration (WrongGPU Preset F or AMD FSR-RR).
            if let Some(backend) = crate::rr::active_backend() {
                let colour_res = host[0].unwrap();
                let depth_res = host[1].unwrap();
                let motion_res = host[2].unwrap();
                let output_res = host[OUTPUT].unwrap();
                let stated_legacy = |i: usize| {
                    let s = if moved.iter().any(|m| m.0 == i) { needs(i) } else { title.resources[i].state };
                    legacy_state(s)
                };
                if let Some(guides) = crate::rr::gather(list, title.render, ctx_flags, Some(colour_res)) {
                    let rr_params = crate::rr::DispatchParams {
                        colour: colour_res,
                        depth: depth_res,
                        motion: motion_res,
                        output: output_res,
                        colour_state: stated_legacy(0),
                        depth_state: stated_legacy(1),
                        motion_state: stated_legacy(2),
                        output_state: stated_legacy(OUTPUT),
                        render: title.render,
                        upscale: title.upscale,
                        jitter: title.jitter,
                        vectors_scale: title.vectors_scale,
                        planes: title.planes,
                        fov: title.fov,
                        ctx_flags,
                        reset: title.reset != 0,
                    };
                    match backend {
                        crate::rr::Backend::WrongGpu => {
                            crate::cardzones::own(list, "layer: WrongGPU DLSS-RR");
                            match crate::rr::wronggpu::evaluate(list, &rr_params, &guides) {
                                Ok(true) => {
                                    crate::rr::eval_succeeded();
                                    crate::rr::took(true);
                                    rr_replaced_upscaler = true;
                                    result = Some(ffx::OK);
                                }
                                Ok(false) => {
                                    crate::rr::took(false);
                                }
                                Err(why) => {
                                    crate::rr::eval_failed(&why);
                                    crate::rr::took(false);
                                }
                            }
                        }
                        crate::rr::Backend::FsrRr => {
                            crate::cardzones::own(list, "layer: AMD FSR Ray Regeneration");
                            match crate::rr::fsr_rr::denoise(list, &rr_params, &guides) {
                                Ok(clean) => {
                                    crate::rr::eval_succeeded();
                                    crate::rr::took(true);
                                    denoised_colour = Some(clean);
                                }
                                Err(why) => {
                                    crate::rr::eval_failed(&why);
                                    crate::rr::took(false);
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                    crate::rr::took(false);
                }
            } else {
                crate::rr::took(false);
            }

            // Optional WrongGPU DLSS Model M Super Resolution (can pair with AMD FSR-RR or run solo).
            if !rr_replaced_upscaler && crate::rr::wronggpu_sr::active() {
                let stated_legacy = |i: usize| {
                    let s = if moved.iter().any(|m| m.0 == i) { needs(i) } else { title.resources[i].state };
                    legacy_state(s)
                };
                let (colour_res, colour_state) = match denoised_colour.as_ref() {
                    Some(clean) => (clean, 0x40u32 | 0x80u32), // ALL_SHADER_RESOURCE
                    None => (host[0].unwrap(), stated_legacy(0)),
                };
                let exp_opt = host[3].map(|e| (e, stated_legacy(3)));
                let sr_params = crate::rr::DispatchParams {
                    colour: colour_res,
                    depth: host[1].unwrap(),
                    motion: host[2].unwrap(),
                    output: host[OUTPUT].unwrap(),
                    colour_state,
                    depth_state: stated_legacy(1),
                    motion_state: stated_legacy(2),
                    output_state: stated_legacy(OUTPUT),
                    render: title.render,
                    upscale: title.upscale,
                    jitter: title.jitter,
                    vectors_scale: title.vectors_scale,
                    planes: title.planes,
                    fov: title.fov,
                    ctx_flags,
                    reset: title.reset != 0 || runtime.reset_next.load(Relaxed),
                };
                crate::cardzones::own(list, "layer: WrongGPU Model M");
                match crate::rr::wronggpu_sr::evaluate(
                    list,
                    &sr_params,
                    exp_opt,
                    title.pre_exposure,
                    title.frame_ms,
                    runtime.max_render,
                ) {
                    Ok(true) => {
                        runtime.reset_next.store(false, Relaxed);
                        rr_replaced_upscaler = true;
                        result = Some(ffx::OK);
                    }
                    Ok(false) => {}
                    Err(why) => {
                        tracing::warn!(why, "WrongGPU Model M failed this frame; falling back to AMD FSR");
                    }
                }
            }

            if !rr_replaced_upscaler {
                let mut d = title;
                d.header.next = std::ptr::null_mut();
                d.command_list = list.list.as_raw();
                for (i, resource) in d.resources.iter_mut().enumerate() {
                    let stated = if moved.iter().any(|m| m.0 == i) { needs(i) } else { title.resources[i].state };
                    *resource = if i == 0
                        && let Some(ref clean) = denoised_colour
                    {
                        ffx::resource(clean, ffx::STATE_PIXEL_COMPUTE_READ)
                    } else {
                        match host[i] {
                            Some(h) => ffx::resource(h, stated),
                            None => ffx::Resource::NONE,
                        }
                    };
                }
                crate::cardzones::own(list, card_name(runtime.library));
                let sharpness = crate::sharpen::strength();
                d.sharpen = u8::from(sharpness > 0.0);
                d.sharpness = sharpness;
                if runtime.library == ffx::Library::Amd {
                    if let Some(pre_exposure) = pre_exposure_override() {
                        d.pre_exposure = pre_exposure;
                    }
                }
                if runtime.reset_next.swap(false, Relaxed) {
                    d.reset = 1;
                }
                let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: the runtime's context, an open host list and live
                // host resources.
                result = Some(unsafe { (api.dispatch)(&mut *context, &d.header) });
            }
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "upscaler (FidelityFX): a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        let after: Vec<_> = moved.iter().map(|&(i, from, to)| (named[i] as usize, u32::MAX, to, from)).collect();
        crate::barriers::title_transitions(list, &after);
        let Some(result) = result else { return };
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            once_failed("dispatching", result);
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        // The frame's depth, motion vectors and camera, for the frame
        // generated at its present.
        crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[1],
                vectors: named[2],
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset: title.reset != 0,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & MV_JITTERED != 0,
                vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
            },
        );
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FidelityFX (FSR, DittoSR) {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}


/// The upscaler version to ask the library for: `LARP_FSR_VERSION` when set (other than
/// `auto`), else FSR 3.1 on RDNA 1 and RDNA 2 (RX 5000 / RX 6000), which lack the FP8 matrix
/// hardware FSR 4 is made for: there FSR 4.1's DP4a fallback costs about 6–10 ms a frame.
/// `None`: the library's newest.
fn wanted_version(requested: Option<&str>, amd_library: bool, generation: Option<crate::amdgen::AmdGen>) -> Option<String> {
    let requested = requested.map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));
    if let Some(want) = requested {
        return Some(want.to_owned());
    }
    let older = matches!(generation, Some(crate::amdgen::AmdGen::Rdna1 | crate::amdgen::AmdGen::Rdna2));
    (amd_library && older).then(|| "3.1".to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn rx_5000_and_6000_default_to_fsr_3_1_and_a_set_version_wins() {
        use crate::amdgen::AmdGen;
        let pick = |req, card| super::wanted_version(req, true, card);
        assert_eq!(pick(None, Some(AmdGen::Rdna2)).as_deref(), Some("3.1"), "RX 6000");
        assert_eq!(pick(None, Some(AmdGen::Rdna1)).as_deref(), Some("3.1"), "RX 5000");
        assert_eq!(pick(Some("auto"), Some(AmdGen::Rdna2)).as_deref(), Some("3.1"));
        assert_eq!(pick(None, Some(AmdGen::Rdna3)), None, "RX 7000 keeps the newest");
        assert_eq!(pick(None, Some(AmdGen::Rdna4)), None, "RX 9000 keeps the newest");
        assert_eq!(pick(None, None), None, "not an AMD card");
        assert_eq!(pick(Some("4"), Some(AmdGen::Rdna2)).as_deref(), Some("4"), "LARP_FSR_VERSION=4 forces it");
        assert_eq!(super::wanted_version(None, false, Some(AmdGen::Rdna2)), None, "another library");
    }

    use super::{normalized_motion_scale, parse_pre_exposure, parse_without_auto_exposure};

    #[test]
    fn motion_scale_becomes_screen_fractions() {
        // Vectors in UV with FFX's scale at the render size, and vectors in pixels with a scale of 1.
        assert_eq!(normalized_motion_scale([2560.0, 1440.0], [2560, 1440]), [1.0, 1.0]);
        assert_eq!(normalized_motion_scale([1.0, 1.0], [2000, 1000]), [0.0005, 0.001]);
        assert_eq!(normalized_motion_scale([-1.0, 1.0], [0, 0]), [-1.0, 1.0]);
    }

    #[test]
    fn auto_exposure_override_only_disables_explicitly() {
        assert!(!parse_without_auto_exposure(None));
        assert!(!parse_without_auto_exposure(Some("1")));
        assert!(!parse_without_auto_exposure(Some("on")));
        assert!(!parse_without_auto_exposure(Some(" true ")));
        assert!(parse_without_auto_exposure(Some("0")));
        assert!(parse_without_auto_exposure(Some(" off ")));
        assert!(parse_without_auto_exposure(Some("FALSE")));
        assert!(parse_without_auto_exposure(Some("no")));
    }

    #[test]
    fn pre_exposure_override_accepts_only_positive_finite_floats() {
        assert_eq!(parse_pre_exposure(None), None);
        assert_eq!(parse_pre_exposure(Some("0.25")), Some(0.25));
        assert_eq!(parse_pre_exposure(Some(" 1.0 ")), Some(1.0));
        assert_eq!(parse_pre_exposure(Some("0")), None);
        assert_eq!(parse_pre_exposure(Some("-0.25")), None);
        assert_eq!(parse_pre_exposure(Some("NaN")), None);
        assert_eq!(parse_pre_exposure(Some("inf")), None);
        assert_eq!(parse_pre_exposure(Some("invalid")), None);
    }
}

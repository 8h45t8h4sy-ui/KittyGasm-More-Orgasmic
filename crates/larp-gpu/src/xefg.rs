//! Intel XeSS frame generation: `LARP_XESS_FG=<2..4>` is the multiplier (2x to 4x, as far as the card offers; cards
//! other than Intel's offer 2x), from Intel's `libxess_fg.dll` and `libxell.dll` (XeSS SDK 3.0) in the folder
//! `LARP_XESS_PATH` names, else in `xess` beside the program. The launcher's Frame Generation box sets
//! `LARP_XESS_FG` in `bin\launch.ps1`. Re-implemented from larp-amd's port (GPL-3.0, as larp).
//!
//! XeSS frame generation is a swap chain: Intel's proxy is made in place of ours at the start ([`swap_chain`]) and
//! generates and paces the frames itself at each present, so this run's FSR and DLSS frame generation
//! ([`crate::dlssfg`]) stay off while it presents: one generator. It needs Intel's latency library (XeLL) beside it,
//! whose markers carry each frame's present id, and latency reduction on.
//!
//! A frame's inputs are what the layer's upscaler dispatch keeps for frame generation ([`crate::dlssfg::dispatched`]:
//! copies of its depth and motion vectors, the jitter, the motion vectors' scale, the camera). They are tagged on the
//! list that copies the frame into the back buffer ([`tag`]), with the picture before the title's interface planes as
//! the HUD-less one, so the interface stays out of the generated frames. Only the layer's upscalers (FSR, DLSS) give
//! inputs: with the title's own, frames are presented as they are.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4};
use windows::core::{GUID, Interface};

type Handle = *mut c_void;
type LogFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void);

const SUCCESS: i32 = 0;
// The SDK's headers: xefg_swapchain.h, xefg_swapchain_d3d12.h, xell.h (XeSS SDK 3.0).
const INIT_INVERTED_DEPTH: u32 = 1 << 0;
const INIT_HIGH_RES_MV: u32 = 1 << 2;
const INIT_JITTERED_MV: u32 = 1 << 4;
const RES_HUDLESS_COLOR: u32 = 0;
const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;
/// A tagged resource is valid only for the list it is tagged on.
const VALID_NOW: u32 = 1;
const UI_MODE_BACKBUFFER_HUDLESS: u32 = 4;
const LOG_WARNING: u32 = 2;
const XELL_SIMULATION_START: u32 = 0;
const XELL_SIMULATION_END: u32 = 1;
const XELL_RENDERSUBMIT_START: u32 = 2;
const XELL_RENDERSUBMIT_END: u32 = 3;
const XELL_PRESENT_START: u32 = 4;
const XELL_PRESENT_END: u32 = 5;

#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: i32,
}

#[repr(C)]
struct FrameConstants {
    view: [f32; 16],
    projection: [f32; 16],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset_history: u32,
    frame_render_time: f32,
}

#[repr(C)]
#[derive(Default)]
struct PresentStatus {
    frames_presented: u32,
    frame_gen_result: i32,
    is_frame_gen_enabled: u32,
}

#[repr(C)]
#[derive(Default)]
struct Properties {
    required_descriptor_count: u32,
    temp_buffer_heap_size: u64,
    temp_texture_heap_size: u64,
    constant_buffer_size: u64,
    max_supported_interpolations: u32,
}

#[repr(C)]
#[derive(Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    bits: u32,
}

// The SDK's structure sizes on x64.
const _: () = {
    assert!(size_of::<InitParams>() == 72);
    assert!(size_of::<ResourceData>() == 40);
    assert!(size_of::<FrameConstants>() == 152);
    assert!(size_of::<Properties>() == 40);
};

/// The SDK's entry points this module calls.
struct Api {
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    set_logging: unsafe extern "C" fn(Handle, u32, LogFn, *mut c_void) -> i32,
    set_latency: unsafe extern "C" fn(Handle, Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(
        Handle,
        HWND,
        *const DXGI_SWAP_CHAIN_DESC1,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const InitParams,
    ) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    properties: unsafe extern "C" fn(Handle, *mut Properties) -> i32,
    set_interpolated: unsafe extern "C" fn(Handle, u32) -> i32,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
    xell_create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    xell_sleep_mode: unsafe extern "C" fn(Handle, *const SleepParams) -> i32,
    xell_sleep: unsafe extern "C" fn(Handle, u32) -> i32,
    xell_marker: unsafe extern "C" fn(Handle, u32, u32) -> i32,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

/// The multiplier `LARP_XESS_FG` asks for, `2`..`4` (an `x` after it is allowed); anything else: 0, off.
fn parse_asked(value: Option<&str>) -> u32 {
    value
        .and_then(|v| v.trim().trim_end_matches(['x', 'X']).parse().ok())
        .filter(|n| (2..=4).contains(n))
        .unwrap_or(0)
}

fn asked() -> u32 {
    static ASKED: OnceLock<u32> = OnceLock::new();
    *ASKED.get_or_init(|| parse_asked(std::env::var("LARP_XESS_FG").ok().as_deref()))
}

/// XeSS frame generation is asked for in this run: the upscaler's dispatch then keeps its inputs.
pub(crate) fn on() -> bool {
    asked() > 0
}

/// Intel's swap chain presents in this run (made with the swap chain). An atomic, not [`RUNNING`]: the presenting
/// thread holds that lock through XeLL's wait ([`sleep`]), and other threads ask this every frame.
pub(crate) fn presents() -> bool {
    PRESENTS.load(Relaxed)
}

static PRESENTS: AtomicBool = AtomicBool::new(false);

/// Pictures shown for each of the title's while it generates now; 0 while it does not.
static SHOWN_EACH: AtomicU32 = AtomicU32::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);

/// For the panel and the menu: the SDK's version and the pictures shown for each of the title's, while it generates.
pub(crate) fn status() -> Option<(String, u32)> {
    let each = SHOWN_EACH.load(Relaxed);
    (each > 1).then(|| (VERSION.get().cloned().unwrap_or_default(), each))
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    // `LARP_XESS_PATH`, else the `xess` folder beside the program (the package's `bin\xess`).
    let dir = match std::env::var("LARP_XESS_PATH").ok().filter(|p| !p.trim().is_empty()) {
        Some(dir) => dir,
        None => std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("xess").to_string_lossy().into_owned()))
            .ok_or("LARP_XESS_PATH is not set and the program's folder is not known")?,
    };
    let open = |name: &str| -> Result<_, String> {
        let path = format!(r"{}\{name}", dir.trim().trim_end_matches(['\\', '/']));
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: a terminated path; the library's own folder is searched for what it loads.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() { Err(format!("no {path}")) } else { Ok(module) }
    };
    let xell = open("libxell.dll")?;
    let fg = open("libxess_fg.dll")?;
    if unlock_asked() {
        unlock(fg.cast());
    }
    let find = |module, name: &CStr| -> Result<usize, String> {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("no {}", name.to_string_lossy()))
    };
    macro_rules! entry {
        ($module:expr, $name:literal) => {
            // SAFETY: the SDK exports it with the field's signature.
            unsafe { std::mem::transmute::<usize, _>(find($module, $name)?) }
        };
    }
    let get_version: unsafe extern "C" fn(*mut Version) -> i32 = entry!(fg, c"xefgSwapChainGetVersion");
    let mut v = Version::default();
    // SAFETY: room for the answer.
    if unsafe { get_version(&mut v) } == SUCCESS {
        let _ = VERSION.set(format!("{}.{}.{}", v.major, v.minor, v.patch));
    }
    Ok(Api {
        create: entry!(fg, c"xefgSwapChainD3D12CreateContext"),
        set_logging: entry!(fg, c"xefgSwapChainSetLoggingCallback"),
        set_latency: entry!(fg, c"xefgSwapChainSetLatencyReduction"),
        init_from_desc: entry!(fg, c"xefgSwapChainD3D12InitFromSwapChainDesc"),
        swap_chain_ptr: entry!(fg, c"xefgSwapChainD3D12GetSwapChainPtr"),
        properties: entry!(fg, c"xefgSwapChainGetProperties"),
        set_interpolated: entry!(fg, c"xefgSwapChainSetNumInterpolatedFrames"),
        set_enabled: entry!(fg, c"xefgSwapChainSetEnabled"),
        tag_resource: entry!(fg, c"xefgSwapChainD3D12TagFrameResource"),
        tag_constants: entry!(fg, c"xefgSwapChainTagFrameConstants"),
        set_present_id: entry!(fg, c"xefgSwapChainSetPresentId"),
        last_status: entry!(fg, c"xefgSwapChainGetLastPresentStatus"),
        xell_create: entry!(xell, c"xellD3D12CreateContext"),
        xell_sleep_mode: entry!(xell, c"xellSetSleepMode"),
        xell_sleep: entry!(xell, c"xellSleep"),
        xell_marker: entry!(xell, c"xellAddMarkerData"),
    })
}

// ---- 3x/4x on cards other than Intel's (`LARP_XESS_UNLOCK`) ------------------------------------------------------
// Intel's frame generation offers one generated frame (2x) on cards other than Intel's. With `LARP_XESS_UNLOCK` on,
// five checks in Intel's `libxess_fg.dll` are patched in this process's memory as soon as it is loaded (the file is
// left as it is), so the multiplier asked for, up to 4x, is used there too. Re-implemented from the OptiScaler fork
// NR-PreSR-MFG's XeMFG unlocker (#20, GPL-3.0, as larp). Each site is checked byte for byte at its place in the
// SDK 3.0.2 build (`libxess_fg.dll` 1.3.1.78, the one the launcher downloads) before any is written; one that does
// not match leaves all five as they are, and frame generation at what Intel offers. Unsupported by Intel, and
// against its licence's terms: off unless asked for.

/// Generated frames the patched checks allow (up to 6x; the multiplier asked for is set within it).
const UNLOCK_CEILING: u8 = 5;

/// The five patches: name, place in the 1.3.1.78 image, the bytes that must be there (`?` any), and what the first
/// of them become.
const UNLOCKS: [(&str, usize, &str, &[u8]); 5] = [
    // A jump past the fallback that clamps the frame count back to one.
    ("frame-count fallback", 0x20_da4f, "0F 85 CC 00 00 00 83 FB 01 0F 86 C3 00 00 00", &[0xE9, 0xCD, 0x00, 0x00, 0x00, 0x90]),
    // A jump past the switch back to the 2x model.
    ("model downgrade", 0x1a_5de4, "74 09 80 79 64 00 74 03 B0 01 C3 32 C0 C3", &[0xEB, 0x06]),
    // The default ceiling.
    ("default ceiling", 0x1a_517d, "BB 03 00 00 00 E8 ? ? ? ? 84 C0 74 0D 48 8B", &[0xBB, UNLOCK_CEILING, 0x00, 0x00, 0x00]),
    // The clamp the context's frame count is recorded with.
    ("override clamp", 0x1a_45c2, "C7 87 6C 01 00 00 01 00 00 00 C6 87 68 01 00 00", &[0xC7, 0x87, 0x6C, 0x01, 0x00, 0x00, UNLOCK_CEILING, 0x00, 0x00, 0x00]),
    // The maximum the properties report.
    ("reported maximum", 0x20_973b, "B8 01 00 00 00 89 47 20 33 C0 48 8B 9C 24", &[0xB8, UNLOCK_CEILING, 0x00, 0x00, 0x00]),
];

fn unlock_asked() -> bool {
    crate::mfg::parse_enabled(std::env::var("LARP_XESS_UNLOCK").ok().as_deref())
}

/// Intel's checks were patched in this run.
static UNLOCKED: AtomicBool = AtomicBool::new(false);

/// Whether `bytes` start with `pattern` (hex bytes, `?` for any).
fn matches(bytes: &[u8], pattern: &str) -> bool {
    let wanted: Vec<Option<u8>> = pattern.split_whitespace().map(|b| u8::from_str_radix(b, 16).ok()).collect();
    bytes.len() >= wanted.len() && wanted.iter().zip(bytes).all(|(w, b)| w.is_none_or(|w| w == *b))
}

/// The image's size from its PE headers, if they are a PE image's.
///
/// # Safety
/// `base` is a loaded module's base.
unsafe fn image_size(base: *const u8) -> Option<usize> {
    // SAFETY: a loaded module's headers are readable; e_lfanew at 0x3C, SizeOfImage at 56 into the optional header.
    unsafe {
        if base.cast::<u16>().read_unaligned() != 0x5A4D {
            return None;
        }
        let nt = base.add(base.add(0x3C).cast::<u32>().read_unaligned() as usize);
        if nt.cast::<u32>().read_unaligned() != 0x4550 {
            return None;
        }
        Some(nt.add(24 + 56).cast::<u32>().read_unaligned() as usize)
    }
}

fn unlock(base: *mut u8) {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the module was just loaded.
    let Some(size) = (unsafe { image_size(base) }) else {
        tracing::warn!("XeSS 3x/4x unlock: libxess_fg.dll is not an image it knows; left as it is");
        return;
    };
    // Every site first: none is written unless all five are where and what they are in 1.3.1.78.
    for (name, at, pattern, _) in UNLOCKS {
        let len = pattern.split_whitespace().count();
        // SAFETY: within the image (checked), in its code section at these places.
        let found = at + len <= size && matches(unsafe { std::slice::from_raw_parts(base.add(at), len) }, pattern);
        if !found {
            tracing::warn!(
                site = name,
                "XeSS 3x/4x unlock: not Intel's SDK 3.0.2 libxess_fg.dll (1.3.1.78); left as it is, frame generation at what Intel offers"
            );
            return;
        }
    }
    for (name, at, _, new) in UNLOCKS {
        // SAFETY: a matched site in the loaded image, made writable for the copy and given back its protection.
        unsafe {
            let site = base.add(at);
            let mut old = 0;
            if VirtualProtect(site.cast(), new.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                tracing::warn!(site = name, "XeSS 3x/4x unlock: a site could not be made writable; stopped there");
                return;
            }
            std::ptr::copy_nonoverlapping(new.as_ptr(), site, new.len());
            VirtualProtect(site.cast(), new.len(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), site.cast(), new.len());
        }
    }
    UNLOCKED.store(true, Relaxed);
    tracing::info!(
        most = UNLOCK_CEILING + 1,
        "XeSS 3x/4x unlock: Intel's frame count checks patched in memory (unsupported by Intel)"
    );
}

fn api() -> Option<&'static Api> {
    match API.get_or_init(load) {
        Ok(api) => Some(api),
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(why, "XeSS frame generation: not loaded; frames are presented as they are");
            }
            None
        }
    }
}

unsafe extern "C" fn log(message: *const c_char, level: u32, _: *mut c_void) {
    if message.is_null() {
        return;
    }
    // SAFETY: the SDK passes a terminated message, valid for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeSS frame generation");
    } else {
        tracing::info!(%text, "XeSS frame generation");
    }
}

/// The contexts in use: XeSS frame generation's and XeLL's, the present id both carry, the flags it was made with.
struct Running {
    fg: Handle,
    xell: Handle,
    id: u32,
    flags: u32,
    enabled: bool,
    /// The present id last given to `xellSleep`.
    slept: Option<u32>,
    meter: Meter,
}

// SAFETY: used under `RUNNING`'s lock, one thread at a time.
unsafe impl Send for Running {}

/// A log line every 5 s on the presents through Intel's swap chain: their rate and the pictures shown, the times
/// between them, XeLL's waits, and the frames generation paused for (no inputs, or a failure).
struct Meter {
    start: std::time::Instant,
    last: Option<std::time::Instant>,
    presents: u32,
    shown: u64,
    longest_ms: f32,
    over_50: u32,
    over_100: u32,
    untagged: u32,
    pauses: u32,
    sleep_ms: f64,
    sleep_longest_ms: f32,
}

impl Meter {
    fn new(last: Option<std::time::Instant>) -> Meter {
        Meter {
            start: std::time::Instant::now(),
            last,
            presents: 0,
            shown: 0,
            longest_ms: 0.0,
            over_50: 0,
            over_100: 0,
            untagged: 0,
            pauses: 0,
            sleep_ms: 0.0,
            sleep_longest_ms: 0.0,
        }
    }

    fn presented(&mut self, shown: u32) {
        let now = std::time::Instant::now();
        if let Some(last) = self.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            self.longest_ms = self.longest_ms.max(ms);
            self.over_50 += u32::from(ms > 50.0);
            self.over_100 += u32::from(ms > 100.0);
        }
        self.last = Some(now);
        self.presents += 1;
        self.shown += u64::from(shown.max(1));
        let secs = now.duration_since(self.start).as_secs_f64();
        if secs >= 5.0 {
            tracing::info!(
                "XeSS frame generation: {:.1} presents a second, {:.1} pictures shown; between presents longest {:.1} ms, \
                 {} over 50 ms, {} over 100 ms; {} without inputs, {} paused; XeLL waited {:.1} ms a present, longest {:.1}",
                f64::from(self.presents) / secs,
                self.shown as f64 / secs,
                self.longest_ms,
                self.over_50,
                self.over_100,
                self.untagged,
                self.pauses,
                self.sleep_ms / f64::from(self.presents.max(1)),
                self.sleep_longest_ms,
            );
            *self = Meter::new(self.last);
        }
    }
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn held() -> std::sync::MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Intel's proxy swap chain for `hwnd`, made in place of a plain one when XeSS frame generation is asked for and can
/// be made; `None` leaves the plain one to the caller. Made for the title's frames: depth inverted, motion vectors at
/// render size and without jitter. A frame of another kind is presented without generation ([`tag`]).
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    if !on() {
        return None;
    }
    let api = api()?;
    let mut xell = null_mut();
    // SAFETY: the host's device and room for the handle.
    if unsafe { (api.xell_create)(device.as_raw(), &mut xell) } != SUCCESS || xell.is_null() {
        tracing::warn!("XeSS frame generation: XeLL could not be made; presenting without it");
        return None;
    }
    // SAFETY: a made XeLL context. Latency reduction on (bit 0): Intel's swap chain generates nothing without it,
    // and each present id is first given to `xellSleep` ([`sleep`]).
    unsafe { (api.xell_sleep_mode)(xell, &SleepParams { minimum_interval_us: 0, bits: 1 }) };
    let mut fg = null_mut();
    // SAFETY: as above.
    if unsafe { (api.create)(device.as_raw(), &mut fg) } != SUCCESS || fg.is_null() {
        tracing::warn!("XeSS frame generation: not supported on this card; presenting without it");
        return None;
    }
    let flags = INIT_INVERTED_DEPTH;
    let params = InitParams {
        application_swap_chain: null_mut(),
        init_flags: flags,
        // As many as the card offers: a fixed count past it is refused ("invalid argument" on cards other than
        // Intel's, which offer one). The multiplier asked for is set below, within it.
        max_interpolated_frames: u32::MAX,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: null_mut(),
        ui_mode: UI_MODE_BACKBUFFER_HUDLESS,
    };
    let mut chain = null_mut();
    // SAFETY: made contexts; the description, the factory and the queue outlive the calls.
    let code = unsafe {
        (api.set_logging)(fg, LOG_WARNING, log, null_mut());
        (api.set_latency)(fg, xell);
        let code = (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &params);
        if code == SUCCESS { (api.swap_chain_ptr)(fg, &IDXGISwapChain4::IID, &mut chain) } else { code }
    };
    if code != SUCCESS || chain.is_null() {
        tracing::warn!(code, "XeSS frame generation: its swap chain could not be made; presenting without it");
        return None;
    }
    let mut props = Properties::default();
    // SAFETY: a made context and room for the answer.
    unsafe { (api.properties)(fg, &mut props) };
    let interpolated = (asked() - 1).min(props.max_supported_interpolations.max(1));
    // SAFETY: as above.
    unsafe { (api.set_interpolated)(fg, interpolated) };
    tracing::info!(
        version = VERSION.get().map_or("?", String::as_str),
        asked = asked(),
        most = props.max_supported_interpolations + 1,
        multiplier = interpolated + 1,
        unlocked = UNLOCKED.load(Relaxed),
        "XeSS frame generation: its swap chain presents"
    );
    *held() = Some(Running { fg, xell, id: 0, flags, enabled: false, slept: None, meter: Meter::new(None) });
    PRESENTS.store(true, Relaxed);
    SHOWN_EACH.store(0, Relaxed);
    // SAFETY: the SDK hands over an IDXGISwapChain4 with a reference that is ours.
    unsafe { IDXGISwapChain4::from_raw(chain) }.cast().ok()
}

/// A matrix's rows, one after another.
fn flat(m: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0; 16];
    for (i, row) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(row);
    }
    out
}

const IDENTITY: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Tags the frame about to be presented on `list`, the one that copies it into the back buffer: its depth and motion
/// vectors, `hudless` (the picture before the interface planes, in `hudless_state`, of `size`) and its constants.
/// Without inputs (no dispatch of the layer's upscaler this frame) generation pauses.
///
/// Returns the depth and motion vector copies it tagged, which the caller holds on the list until the list has run
/// (larp-amd #639): Intel's swap chain records its reads of them into `list`, while their other holders (the layer's
/// copy slot, the title's list that wrote them) can let them go first: a new pair is made when the title's textures
/// change size, and the title's list is reset once it has run, while this one may still wait for the card.
#[must_use]
pub(crate) fn tag(
    list: &ID3D12GraphicsCommandList,
    hudless: &ID3D12Resource,
    hudless_state: D3D12_RESOURCE_STATES,
    size: [u32; 2],
) -> Option<[ID3D12Resource; 2]> {
    let mut running = held();
    let r = running.as_mut()?;
    let api = api()?;
    let id = r.id;
    sleep(api, r);
    // SAFETY: a live XeLL context; markers of this present's id.
    unsafe {
        for marker in [XELL_SIMULATION_START, XELL_SIMULATION_END, XELL_RENDERSUBMIT_START] {
            (api.xell_marker)(r.xell, id, marker);
        }
    }
    let Some(input) = crate::dlssfg::take_for_xefg() else {
        r.meter.untagged += 1;
        set_enabled(api, r, false);
        return None;
    };
    let want = (if input.depth_inverted { INIT_INVERTED_DEPTH } else { 0 })
        | (if input.vectors_jittered { INIT_JITTERED_MV } else { 0 })
        | (if input.vectors_at_output { INIT_HIGH_RES_MV } else { 0 });
    if want != r.flags {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                made = r.flags,
                frame = want,
                "XeSS frame generation: the frame's depth or motion vectors are of another kind than it was made for; \
                 presented as it is (said once)"
            );
        }
        set_enabled(api, r, false);
        return None;
    }
    let data = |kind: u32, resource: &ID3D12Resource, size: [u32; 2], state: D3D12_RESOURCE_STATES| ResourceData {
        kind,
        validity: VALID_NOW,
        base: [0, 0],
        size,
        resource: resource.as_raw(),
        incoming_state: state.0,
    };
    let rest = crate::dlssfg::XEFG_INPUT_STATE;
    let (view, projection) = input.camera.map_or((IDENTITY, IDENTITY), |(v, p)| (flat(v), flat(p)));
    let constants = FrameConstants {
        view,
        projection,
        jitter: input.jitter,
        motion_scale: input.vectors_scale,
        reset_history: u32::from(input.reset || !r.enabled),
        frame_render_time: 0.0,
    };
    let raw = list.as_raw();
    // SAFETY: a live context and an open list; the caller holds the resources until the list has run.
    let code = unsafe {
        let mut code = (api.tag_resource)(r.fg, raw, id, &data(RES_DEPTH, &input.depth, input.vectors_size, rest));
        if code == SUCCESS {
            code = (api.tag_resource)(r.fg, raw, id, &data(RES_MOTION_VECTOR, &input.vectors, input.vectors_size, rest));
        }
        if code == SUCCESS {
            code = (api.tag_resource)(r.fg, raw, id, &data(RES_HUDLESS_COLOR, hudless, size, hudless_state));
        }
        if code == SUCCESS {
            code = (api.tag_constants)(r.fg, id, &constants);
        }
        code
    };
    if code != SUCCESS {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(code, "XeSS frame generation: a frame could not be tagged; presented as it is (said once)");
        }
        set_enabled(api, r, false);
        // Some may be in the list already, recorded before the failure.
        return Some([input.depth, input.vectors]);
    }
    set_enabled(api, r, true);
    Some([input.depth, input.vectors])
}

/// XeLL's wait before the frame of `r.id`, once for each id: with latency reduction on, the first XeLL call of an id.
fn sleep(api: &Api, r: &mut Running) {
    if r.slept != Some(r.id) {
        let started = std::time::Instant::now();
        // SAFETY: a live XeLL context.
        unsafe { (api.xell_sleep)(r.xell, r.id) };
        let ms = started.elapsed().as_secs_f32() * 1000.0;
        r.meter.sleep_ms += f64::from(ms);
        r.meter.sleep_longest_ms = r.meter.sleep_longest_ms.max(ms);
        r.slept = Some(r.id);
    }
}

fn set_enabled(api: &Api, r: &mut Running, on: bool) {
    if r.enabled != on {
        // SAFETY: a live context.
        unsafe { (api.set_enabled)(r.fg, u32::from(on)) };
        r.enabled = on;
        if !on {
            r.meter.pauses += 1;
            SHOWN_EACH.store(0, Relaxed);
        }
    }
}

/// Right before the swap chain's present: the frame's id, handed to it.
pub(crate) fn before_present() {
    let running = held();
    // Not running: nothing loaded, nothing to say (the "not loaded" line is for a run that asked).
    let Some(r) = running.as_ref() else { return };
    let Some(api) = api() else { return };
    // SAFETY: live contexts.
    unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_RENDERSUBMIT_END);
        (api.set_present_id)(r.fg, r.id);
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_START);
    }
}

/// Right after the swap chain's present: what it showed.
pub(crate) fn after_present() {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    let mut status = PresentStatus::default();
    // SAFETY: live contexts and room for the answer.
    unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_END);
        (api.last_status)(r.fg, &mut status);
    }
    r.id = r.id.wrapping_add(1);
    r.meter.presented(status.frames_presented);
    // The next frame starts here, on the presenting thread: XeLL's wait for it.
    sleep(api, r);
    if r.enabled && status.frame_gen_result < 0 {
        // The first few only: generation is enabled again at the next tagged frame, so a failure that lasts would
        // say it every other frame.
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 20 {
            tracing::warn!(
                result = status.frame_gen_result,
                "XeSS frame generation: generating failed; paused for this frame"
            );
        }
        set_enabled(api, r, false);
        return;
    }
    if status.frames_presented > 1 {
        if GENERATED.fetch_add(u64::from(status.frames_presented - 1), Relaxed) == 0 {
            tracing::info!(shown = status.frames_presented, "XeSS frame generation: generating");
        }
        SHOWN_EACH.store(status.frames_presented, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unlock_site_matches_its_bytes_with_any_byte_where_a_question_mark_is() {
        assert!(matches(&[0xBB, 0x03, 0, 0, 0, 0xE8, 1, 2, 3, 4, 0x84, 0xC0, 0x74, 0x0D, 0x48, 0x8B], UNLOCKS[2].2));
        assert!(!matches(&[0xBB, 0x05, 0, 0, 0, 0xE8, 1, 2, 3, 4, 0x84, 0xC0, 0x74, 0x0D, 0x48, 0x8B], UNLOCKS[2].2));
        assert!(!matches(&[0xBB, 0x03], UNLOCKS[2].2));
    }

    #[test]
    fn each_unlock_writes_no_more_than_its_checked_bytes_and_starts_where_they_differ() {
        for (name, _, pattern, new) in UNLOCKS {
            let checked: Vec<Option<u8>> = pattern.split_whitespace().map(|b| u8::from_str_radix(b, 16).ok()).collect();
            assert!(new.len() <= checked.len(), "{name}");
            assert!(checked[..new.len()].iter().all(Option::is_some), "{name} writes over an unchecked byte");
            assert!(checked.iter().zip(new.iter()).any(|(c, n)| *c != Some(*n)), "{name} changes nothing");
        }
    }

    #[test]
    fn the_multiplier_asked_for_is_2_to_4_with_or_without_an_x() {
        assert_eq!(parse_asked(Some("2")), 2);
        assert_eq!(parse_asked(Some(" 3x ")), 3);
        assert_eq!(parse_asked(Some("4X")), 4);
        for off in [None, Some(""), Some("1"), Some("5"), Some("on"), Some("0")] {
            assert_eq!(parse_asked(off), 0, "{off:?}");
        }
    }

    #[test]
    fn a_matrix_is_flattened_row_after_row() {
        let m = [[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0], [9.0, 10.0, 11.0, 12.0], [13.0, 14.0, 15.0, 16.0]];
        assert_eq!(flat(m), std::array::from_fn(|i| (i + 1) as f32));
    }
}

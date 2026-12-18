//! HDR10 presentation (`LARP_HDR=1`) and native HDR output calibration:
//! - Queries the host display's HDR luminance via `IDXGIOutput6::GetDesc1`
//!   (preferring the monitor the game window sits on) for `XDisplayTryEnableHdrMode`.
//! - Configures the swap chain color space (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`)
//!   and HDR10 SMPTE ST.2086 metadata.
//! - Maintains a 64-byte live GPU upload buffer at `larp_shader::emit::hdr_params_slot()`
//!   (`heap_view_slot() + 3`) read by the lockstep `PS_BlitHDRACES` (`76cf21306691cd0c`)
//!   and `PS_BlitUISDRToBackbuffer` (`6cf64d35bc433830`) shader replacements.
//!
//! Ported from Darner (`host/hdr.rs`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10, DXGI_OUTPUT_DESC1,
    IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::core::Interface;

static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);
static HDR_CONFIGURED: AtomicBool = AtomicBool::new(false);

/// Records the `hdr` option from `settings.ini` (`crate::settings`) before swap
/// chain creation. Explicit `LARP_HDR` / `DARNER_HDR` env vars take precedence.
pub fn set_configured(on: bool) {
    HDR_CONFIGURED.store(on, Ordering::Relaxed);
}

/// Whether HDR10 output was opted in via `LARP_HDR=1` (or `hdr = on` in `settings.ini`).
pub fn hdr_enabled() -> bool {
    if let Ok(v) = std::env::var("LARP_HDR") {
        let t = v.trim();
        if !t.is_empty() {
            return asked_on(t);
        }
    }
    if let Ok(v) = std::env::var("DARNER_HDR") {
        let t = v.trim();
        if !t.is_empty() {
            return asked_on(t);
        }
    }
    HDR_CONFIGURED.load(Ordering::Relaxed)
}

/// Whether a `LARP_HDR` value asks for HDR10: `1` / `on` / `true` (spaces trimmed).
fn asked_on(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")
}

/// Whether the swap chain is currently presenting in HDR10 (PQ / BT.2020).
pub fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

/// SDR UI paper white brightness in nits on an HDR10 output (`LARP_HDR_PAPER_WHITE`, 80..=500, default 150).
pub fn paper_white() -> f32 {
    static NITS: OnceLock<f32> = OnceLock::new();
    *NITS.get_or_init(|| {
        std::env::var("LARP_HDR_PAPER_WHITE")
            .or_else(|_| std::env::var("DARNER_HDR_PAPER_WHITE"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(150.0)
            .clamp(80.0, 500.0)
    })
}

fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    let mut all: Vec<DXGI_OUTPUT_DESC1> = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut a = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0u32;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(output6) = output.cast::<IDXGIOutput6>()
                    && let Ok(desc) = output6.GetDesc1()
                {
                    all.push(desc);
                }
                o += 1;
            }
            a += 1;
        }
    }
    let window_mon: Option<HMONITOR> = crate::host::title_window().map(|hwnd| {
        // SAFETY: live window handle from the current process.
        unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
    });
    if let Some(mon) = window_mon
        && let Some(i) = all.iter().position(|d| {
            d.Monitor == mon && d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        })
    {
        return Some(all[i]);
    }
    let picked = pick_output(&all, |d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)?;
    Some(all[picked])
}

fn pick_output<T>(all: &[T], hdr: impl Fn(&T) -> bool) -> Option<usize> {
    all.iter().position(hdr).or((!all.is_empty()).then_some(0))
}

fn metadata([min, max, max_full]: [f32; 3]) -> DXGI_HDR_METADATA_HDR10 {
    let xy = |x: f64, y: f64| [(x * 50000.0).round() as u16, (y * 50000.0).round() as u16];
    let nits = |n: f32| n.clamp(0.0, 10000.0).round() as u16;
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: xy(0.708, 0.292),
        GreenPrimary: xy(0.170, 0.797),
        BluePrimary: xy(0.131, 0.046),
        WhitePoint: xy(0.3127, 0.3290),
        MaxMasteringLuminance: max.clamp(0.0, 10000.0).round() as u32,
        MinMasteringLuminance: (min.clamp(0.0, 1.0) * 10000.0).round() as u32,
        MaxContentLightLevel: nits(max),
        MaxFrameAverageLightLevel: nits(max_full),
    }
}

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// `LARP_HDR=1` and the Windows display is in HDR mode.
pub fn display_info() -> Option<[f32; 3]> {
    static INFO: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    *INFO.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return None;
        };
        tracing::info!(
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return None;
        }
        let override_max = std::env::var("LARP_HDR_MAX_NITS")
            .or_else(|_| std::env::var("DARNER_HDR_MAX_NITS"))
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|n| n.clamp(200.0, 10_000.0));
        let min = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() {
            d.MinLuminance
        } else {
            0.001
        };
        let mut max = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() {
            d.MaxLuminance
        } else {
            1000.0
        };
        let mut max_full = if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite() {
            d.MaxFullFrameLuminance
        } else {
            max
        };
        if let Some(m) = override_max {
            max = m;
            max_full = max_full.min(m);
        }
        Some([min, max, max_full])
    })
}

/// Configures the swap chain color space for HDR10 when `LARP_HDR=1` is active
/// and the back buffer is 10-bit (`DXGI_FORMAT_R10G10B10A2_UNORM`).
pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    let want_hdr = display_info().is_some() && format == DXGI_FORMAT_R10G10B10A2_UNORM;
    let cs = if want_hdr {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    };
    let ok = unsafe { swap_chain.SetColorSpace1(cs) }.is_ok();
    HDR_ACTIVE.store(want_hdr && ok, Ordering::Relaxed);
    sync_gpu_params();
    if want_hdr {
        if ok {
            if let (Some(info), Ok(sc4)) = (display_info(), swap_chain.cast::<IDXGISwapChain4>()) {
                let m = metadata(info);
                // SAFETY: live swap chain; `m` is a plain POD struct of integers.
                let set = unsafe {
                    let bytes = std::slice::from_raw_parts(
                        std::ptr::from_ref(&m).cast::<u8>(),
                        std::mem::size_of_val(&m),
                    );
                    sc4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes))
                };
                if let Err(e) = set {
                    tracing::debug!(error = %e, "swap chain: HDR10 metadata not set");
                }
            }
            tracing::info!("swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active");
        } else {
            tracing::warn!("swap chain: SetColorSpace1(HDR10) failed; presenting SDR");
        }
    }
}

/// Live native HDR calibration parameters written to the GPU upload buffer at
/// `larp_shader::emit::hdr_params_slot()` (`heap_view_slot() + 3`) and read by
/// the lockstep `PS_BlitHDRACES` and `PS_BlitUISDRToBackbuffer` replacements.
const HDR_PARAMS_MAGIC: u32 = 0x4844_5231; // 'HDR1'
const HDR_PARAMS_BYTES: u64 = 64;

/// Default ITU-R BT.2408 reference diffuse white (nits).
const DEFAULT_PAPER_WHITE_NITS: f32 = 203.0;
const DEFAULT_BLACK_FLOOR_NITS: f32 = 0.0;
const DEFAULT_SHOULDER_START: f32 = 0.65;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct GpuHdrParams {
    magic: u32,
    flags: u32, // bit 0: fix enabled && hdr_active()
    peak_nits: f32,
    paper_white_nits: f32,
    ui_white_nits: f32,
    tonemap_mode: u32, // 0: neutwo, 1: soft_knee, 2: dice, 3: passthrough
    black_floor_nits: f32,
    contrast: f32,
    saturation: f32,
    shoulder_start: f32,
    _reserved: [u32; 6],
}

const _: () = assert!(std::mem::size_of::<GpuHdrParams>() == HDR_PARAMS_BYTES as usize);

#[derive(Clone, Copy, Debug)]
struct HdrFixConfig {
    enabled: bool,
    /// `None`: auto-detected from Windows DXGI `display_info()` (falls back to 1000 nits).
    peak_override: Option<f32>,
    paper_white_nits: f32,
    ui_white_nits: f32,
    tonemap_mode: u32,
    black_floor_nits: f32,
    contrast: f32,
    saturation: f32,
}

impl Default for HdrFixConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            peak_override: None,
            paper_white_nits: DEFAULT_PAPER_WHITE_NITS,
            ui_white_nits: DEFAULT_PAPER_WHITE_NITS,
            tonemap_mode: 0,
            black_floor_nits: DEFAULT_BLACK_FLOOR_NITS,
            contrast: 1.0,
            saturation: 1.0,
        }
    }
}

static FIX_CFG: Mutex<HdrFixConfig> = Mutex::new(HdrFixConfig {
    enabled: true,
    peak_override: None,
    paper_white_nits: DEFAULT_PAPER_WHITE_NITS,
    ui_white_nits: DEFAULT_PAPER_WHITE_NITS,
    tonemap_mode: 0,
    black_floor_nits: DEFAULT_BLACK_FLOOR_NITS,
    contrast: 1.0,
    saturation: 1.0,
});

struct ParamsBuffer {
    buffer: ID3D12Resource,
    data: usize,
    last: Mutex<Option<GpuHdrParams>>,
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistently mapped upload buffer.
unsafe impl Send for ParamsBuffer {}
// SAFETY: as above.
unsafe impl Sync for ParamsBuffer {}

static PARAMS_BUF: OnceLock<Option<ParamsBuffer>> = OnceLock::new();

fn cfg() -> std::sync::MutexGuard<'static, HdrFixConfig> {
    FIX_CFG.lock().unwrap_or_else(|e| e.into_inner())
}

fn params_buffer() -> Option<&'static ParamsBuffer> {
    PARAMS_BUF
        .get_or_init(|| {
            let (buffer, data) = crate::host::host()?.upload_buffer(crate::hostmem::Pool::Upload, HDR_PARAMS_BYTES)?;
            crate::host::name(&buffer, || "hdr calibration params".into());
            let made = ParamsBuffer {
                buffer,
                data: data as usize,
                last: Mutex::new(None),
            };
            write_params(&made, current_gpu_params());
            tracing::info!(
                slot = larp_shader::emit::hdr_params_slot(),
                "HDR fix: live calibration buffer bound"
            );
            Some(made)
        })
        .as_ref()
}

fn write_params(buf: &ParamsBuffer, params: GpuHdrParams) {
    let mut last = buf.last.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(params) {
        return;
    }
    // SAFETY: persistently mapped 64-byte upload buffer owned for process lifetime.
    unsafe {
        std::ptr::write_volatile(buf.data as *mut GpuHdrParams, params);
    }
    *last = Some(params);
}

/// Binds the live HDR calibration parameter buffer at `hdr_params_slot()` in
/// view heap `heap` when `first_dynamic` matches `heap_view_slot()`.
pub(crate) fn show(heap: &crate::descriptor::host::HostHeap, first_dynamic: u32) {
    let slot = larp_shader::emit::hdr_params_slot();
    if first_dynamic + 3 != slot {
        return;
    }
    if let Some(buf) = params_buffer() {
        write_params(buf, current_gpu_params());
        heap.raw_at(slot, &buf.buffer, 0, HDR_PARAMS_BYTES);
    }
}

/// Updates the persistently mapped GPU HDR parameter buffer whenever any live
/// F10 HDR Fix setting changes (cheap no-op when unchanged).
pub(crate) fn sync_gpu_params() {
    if let Some(Some(buf)) = PARAMS_BUF.get() {
        write_params(buf, current_gpu_params());
    }
}

/// Enables or disables the native HDR shader fix (`None`: default on).
pub fn ask_fix(enabled: Option<bool>) {
    cfg().enabled = enabled.unwrap_or(true);
    sync_gpu_params();
}

/// Sets the peak brightness target in nits (`None`: auto from Windows DXGI HDR).
pub fn ask_peak_nits(nits: Option<f32>) {
    cfg().peak_override = nits.filter(|v| v.is_finite()).map(|v| v.clamp(400.0, 4000.0));
    sync_gpu_params();
}

/// Sets scene diffuse paper white in nits (`None`: ITU-R BT.2408 203 nits).
pub fn ask_scene_white(nits: Option<f32>) {
    cfg().paper_white_nits = nits
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_PAPER_WHITE_NITS)
        .clamp(80.0, 500.0);
    sync_gpu_params();
}

/// Sets HUD/UI paper white in nits (`None`: 203 nits).
pub fn ask_ui_white(nits: Option<f32>) {
    cfg().ui_white_nits = nits
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_PAPER_WHITE_NITS)
        .clamp(80.0, 500.0);
    sync_gpu_params();
}

/// Sets the highlight roll-off curve (`0`: Neutwo, `1`: Soft Knee, `2`: DICE, `3`: Passthrough).
pub fn ask_tonemap(mode: Option<u32>) {
    cfg().tonemap_mode = mode.filter(|&m| m <= 3).unwrap_or(0);
    sync_gpu_params();
}

/// Sets optional residual LUT black-floor trim in nits (`None`: 0.000 nits).
pub fn ask_black_floor(nits: Option<f32>) {
    cfg().black_floor_nits = nits
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_BLACK_FLOOR_NITS)
        .clamp(0.0, 0.05);
    sync_gpu_params();
}

/// Sets midtone contrast pivot (`None`: 1.00).
pub fn ask_contrast(value: Option<f32>) {
    cfg().contrast = value.filter(|v| v.is_finite()).unwrap_or(1.0).clamp(0.80, 1.25);
    sync_gpu_params();
}

/// Sets AP1 saturation multiplier (`None`: 1.00).
pub fn ask_saturation(value: Option<f32>) {
    cfg().saturation = value.filter(|v| v.is_finite()).unwrap_or(1.0).clamp(0.75, 1.30);
    sync_gpu_params();
}

/// Parses a highlight roll-off curve name or numeric code (`0..=3`).
pub fn parse_tonemap_mode(text: &str) -> Option<u32> {
    match text.trim().to_ascii_lowercase().as_str() {
        "0" | "neutwo" => Some(0),
        "1" | "soft_knee" | "soft-knee" | "softknee" => Some(1),
        "2" | "dice" => Some(2),
        "3" | "passthrough" | "bypass" | "clip" => Some(3),
        _ => None,
    }
}

fn tonemap_label(mode: u32) -> &'static str {
    match mode {
        0 => "Neutwo",
        1 => "Soft Knee",
        2 => "DICE",
        3 => "Passthrough",
        _ => "Neutwo",
    }
}

fn resolve_gpu_params(c: HdrFixConfig, display_max: Option<f32>, active: bool) -> GpuHdrParams {
    let auto_peak = display_max.unwrap_or(1000.0).clamp(400.0, 4000.0);
    let peak_nits = c.peak_override.unwrap_or(auto_peak).clamp(400.0, 4000.0);
    GpuHdrParams {
        magic: HDR_PARAMS_MAGIC,
        flags: u32::from(c.enabled && active),
        peak_nits,
        paper_white_nits: c.paper_white_nits,
        ui_white_nits: c.ui_white_nits,
        tonemap_mode: c.tonemap_mode,
        black_floor_nits: c.black_floor_nits,
        contrast: c.contrast,
        saturation: c.saturation,
        shoulder_start: DEFAULT_SHOULDER_START,
        _reserved: [0; 6],
    }
}

fn current_gpu_params() -> GpuHdrParams {
    let c = *cfg();
    let display_max = display_info().map(|[_, max, _]| max);
    resolve_gpu_params(c, display_max, hdr_active())
}

/// Live status line for the F10 HDR Fix settings rows.
pub fn fix_status() -> String {
    let c = *cfg();
    let display_max = display_info().map(|[_, max, _]| max);
    let p = resolve_gpu_params(c, display_max, hdr_active());
    if !c.enabled {
        return "Off: using vanilla game HDR output.".into();
    }
    let peak_src = if c.peak_override.is_some() { "manual" } else { "auto DXGI" };
    if !hdr_active() {
        return format!(
            "Armed ({:.0} nits peak [{peak_src}], {:.0} nits white, {}) — waiting for HDR10 output.",
            p.peak_nits,
            p.paper_white_nits,
            tonemap_label(p.tonemap_mode)
        );
    }
    format!(
        "Active: {:.0} nits peak ({peak_src}), {:.0} nits white, {:.0} nits UI, {}, black -{:.3} nits.",
        p.peak_nits,
        p.paper_white_nits,
        p.ui_white_nits,
        tonemap_label(p.tonemap_mode),
        p.black_floor_nits
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_is_asked_for_by_1_with_spaces_around_it() {
        // `set LARP_HDR=1 && larp.exe ...` in cmd leaves `1 `.
        for v in ["1", "1 ", " 1", "\t1\r\n", "on", "ON", "true"] {
            assert!(asked_on(v), "{v:?} asks for HDR");
        }
        for v in ["", "0", " 0 ", "10", "off", "false"] {
            assert!(!asked_on(v), "{v:?} does not");
        }
    }

    #[test]
    fn an_hdr_display_is_picked_before_the_first() {
        assert_eq!(pick_output(&[false, true, true], |&h| h), Some(1));
        assert_eq!(pick_output(&[false, false], |&h| h), Some(0));
        assert_eq!(pick_output::<bool>(&[], |&h| h), None);
    }

    #[test]
    fn hdr_fix_uses_dxgi_peak_when_unset_and_disables_in_sdr() {
        let cfg = HdrFixConfig::default();
        // Auto-detected DisplayHDR 400 display.
        let p400 = resolve_gpu_params(cfg, Some(420.0), true);
        assert_eq!(p400.magic, HDR_PARAMS_MAGIC);
        assert_eq!(p400.flags, 1);
        assert_eq!(p400.peak_nits, 420.0);
        assert_eq!(p400.paper_white_nits, 203.0);
        assert_eq!(p400.black_floor_nits, 0.0);

        // SDR swap chain always forces flags = 0 (verbatim vanilla fallback).
        let sdr = resolve_gpu_params(cfg, Some(1000.0), false);
        assert_eq!(sdr.flags, 0);

        // Explicit manual override wins over DXGI.
        let mut custom = cfg;
        custom.peak_override = Some(1400.0);
        let p1400 = resolve_gpu_params(custom, Some(420.0), true);
        assert_eq!(p1400.peak_nits, 1400.0);
    }

    #[test]
    fn tonemap_mode_parser_accepts_names_and_numbers() {
        assert_eq!(parse_tonemap_mode("neutwo"), Some(0));
        assert_eq!(parse_tonemap_mode("0"), Some(0));
        assert_eq!(parse_tonemap_mode("soft_knee"), Some(1));
        assert_eq!(parse_tonemap_mode("DICE"), Some(2));
        assert_eq!(parse_tonemap_mode("passthrough"), Some(3));
        assert_eq!(parse_tonemap_mode("invalid"), None);
    }
}

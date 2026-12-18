//! Direct 1:1 mouse camera (`LARP_MOUSE_CAMERA=direct`), for build 1.0.2.1
//! (RVAs from the preferred base `0x140000000`). Off by default: the mouse
//! then keeps turning the right stick (`gameinput::mouse`).
//!
//! Ported from Darner (`crates/darner-hle/src/mousehook.rs`, GPL-3.0,
//! TrustNo1, git.gtahub.st/trustno1/Darner): the look hook and the radial
//! wheel check.
//!
//! Hooks `look_pull` (`0x140e4e3d0`), the one consumer that fills the
//! `LookInputBlock` `(dHeading, dPitch)` radian deltas for both of the
//! title's look cameras. When it returns, the raw mouse motion since the last
//! call, times the sensitivity and the title's own zoom scale (`[block +
//! 0x30]`, `[block + 0x34]`), is added to the deltas `[block + 0x00]`
//! (heading) and `[block + 0x04]` (pitch): no stick, no dead zone, no
//! smoothing, no acceleration. While the weapon / radio wheel is open, or
//! the title has not asked for the camera lately (menus, the map), the mouse
//! goes to the right stick as before. Nothing is hooked unless the hook's
//! prologue matches that build's bytes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;

const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c; // joaat("hud_quick_select"): weapon / equipment / radio wheel
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2; // joaat("pause_menu")
const HUD_SHOP_MENU: u32 = 0x4ce0_2008; // joaat("shop_menu")

/// Radians per mouse count at `sensitivity = 1.0` (Darner's default).
const DEFAULT_CAMERA_SENS: f32 = 0.0015;
/// The camera counts as live while the title asked for it this recently.
const LIVE_US: u64 = 100_000;
/// A second look camera that asks within this time gets the same motion.
const BLEND_US: u64 = 1_500;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

/// The image, once the look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Cached radial-wheel flag refreshed on the 8 ms poll so `look_returned` avoids
/// walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Mouse counts not yet given to the camera.
static CAM_DX: AtomicI32 = AtomicI32::new(0);
static CAM_DY: AtomicI32 = AtomicI32::new(0);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// The last hand-out (for the second camera) and the anti-judder filter's
/// carry.
static BLEND_LATCH: Mutex<Latch> = Mutex::new(Latch {
    block: 0,
    us: 0,
    dx: 0.0,
    dy: 0.0,
    smoother: Smoother { rem: [0.0; 2], prev: [0.0; 2] },
});

struct Latch {
    block: usize,
    us: u64,
    dx: f32,
    dy: f32,
    smoother: Smoother,
}

/// `LARP_MOUSE_SMOOTH`: `auto` (the default), `off` (or `0`: the raw counts
/// each hand-out), or a fixed share between 0.35 and 1.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Smooth {
    Off,
    Auto,
    Fixed(f32),
}

impl Smooth {
    fn parse(value: Option<&str>) -> Smooth {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("" | "auto" | "on" | "1") => Smooth::Auto,
            Some("0" | "off" | "false" | "no" | "raw") => Smooth::Off,
            Some(v) => match v.parse::<f32>() {
                Ok(a) if a.is_finite() && (0.35..1.0).contains(&a) => Smooth::Fixed(a),
                Ok(a) if a.is_finite() && (0.999..=1.0).contains(&a) => Smooth::Off,
                _ => Smooth::Auto,
            },
        }
    }
}

static SMOOTH: LazyLock<Smooth> = LazyLock::new(|| Smooth::parse(std::env::var("LARP_MOUSE_SMOOTH").ok().as_deref()));

/// The mouse's anti-judder (`LARP_MOUSE_SMOOTH`, on: `auto`), from
/// LarpCeption's `mousehook.rs` as rickestrickster ported it to LARP-RR
/// (a022f9538, GPL-3.0-or-later). A slow pan gives the camera a whole number
/// of counts per hand-out, 0, 1 or 2 by turns, and the frames' intervals
/// vary: the view steps. Each hand-out gives a share of the counts so far
/// (0.78 below 350 counts a second, rising to all of them at 900) and
/// carries the rest to the next, so over a pan the camera turns by exactly
/// the counts the mouse moved (nothing is lost or added); a reversal, a fast
/// flick and the tail when the mouse stops are given whole at once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Smoother {
    /// Per axis: the counts carried, and what the last hand-out gave.
    rem: [f32; 2],
    prev: [f32; 2],
}

impl Smoother {
    fn clear(&mut self) {
        *self = Smoother::default();
    }

    /// The share of the counts to give now.
    fn share(mode: Smooth, raw: f32, total: f32, prev: f32, speed: f32) -> f32 {
        match mode {
            Smooth::Off => 1.0,
            // A reversal: at once.
            _ if (raw != 0.0 && raw * prev < 0.0) || total * prev < 0.0 => 1.0,
            // The mouse stopped: the tail, at once when it is under a count.
            _ if raw == 0.0 => {
                if total.abs() < 0.35 {
                    1.0
                } else {
                    0.85
                }
            }
            Smooth::Fixed(a) => a,
            Smooth::Auto => {
                const LOW: f32 = 350.0;
                const HIGH: f32 = 900.0;
                const BASE: f32 = 0.78;
                BASE + (1.0 - BASE) * ((speed - LOW) / (HIGH - LOW)).clamp(0.0, 1.0)
            }
        }
    }

    /// The counts to give the camera for `raw` counts over `dt_us`.
    fn step(&mut self, mode: Smooth, raw: [i32; 2], dt_us: u64) -> [f32; 2] {
        let raw = raw.map(|r| r as f32);
        let dt = dt_us.clamp(1_000, 100_000) as f32 * 1e-6;
        let speed = raw[0].hypot(raw[1]) / dt;
        let mut out = [0.0; 2];
        for i in 0..2 {
            let total = self.rem[i] + raw[i];
            if total == 0.0 {
                (self.rem[i], self.prev[i]) = (0.0, 0.0);
                continue;
            }
            let give = total * Smoother::share(mode, raw[i], total, self.prev[i], speed);
            self.rem[i] = if (total - give).abs() < 1e-4 { 0.0 } else { total - give };
            self.prev[i] = give;
            out[i] = give;
        }
        out
    }
}
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no" | "stick" | "emulated"),
    }
}

/// Direct 1:1 mouse camera is on by default unless opted out via
/// `LARP_MOUSE_CAMERA=stick|0|off|false|emulated`, so the hook installs even
/// when starting in Gamepad mode and switches live with [`mouse::mnk_enabled`].
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    parse_direct_camera(std::env::var("LARP_MOUSE_CAMERA").ok().as_deref())
});
/// Radians per count at `sensitivity = 1.0` (`LARP_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("LARP_MOUSE_CAMERA_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.00005..=0.05).contains(v))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});

thread_local! {
    /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The mapped image's size, from its headers.
fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    if rva.saturating_add(n) > image_size(base) {
        return Vec::new();
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

/// Whether the direct 1:1 mouse camera hook is installed (`LARP_MOUSE_CAMERA=direct`).
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Refreshes the cached radial-wheel state from the 8 ms input poll thread.
pub fn refresh_radial_wheel_cache() -> bool {
    let open = is_radial_wheel_active();
    RADIAL_WHEEL_CACHED.store(open, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    open
}

fn cached_radial_wheel_active() -> bool {
    let last = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 && mouse::mnk_enabled() {
        CAM_DX.fetch_add(dx, Ordering::Relaxed);
        CAM_DY.fetch_add(dy, Ordering::Relaxed);
    }
}

/// Drops motion not yet given to the camera (the mouse was let go).
pub fn clear_motion() {
    CAM_DX.store(0, Ordering::Relaxed);
    CAM_DY.store(0, Ordering::Relaxed);
    BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()).smoother.clear();
}

fn camera_live_when(
    installed: bool,
    mnk_enabled: bool,
    rs_mouse_active: bool,
    recent: bool,
    radial_open: bool,
) -> bool {
    installed && mnk_enabled && !rs_mouse_active && recent && !radial_open
}

/// Whether the mouse turns the camera directly now: the hook is in, mouse and
/// keyboard controls are active, the title asked for the camera lately, and no
/// weapon / radio wheel is open. Otherwise the mouse goes to the right stick.
pub fn camera_live() -> bool {
    let installed = BASE.load(Ordering::Relaxed) != 0;
    let mnk = mouse::mnk_enabled();
    let rs = mouse::right_stick_mouse_active();
    if !installed || !mnk || rs {
        return false;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    let recent = last != 0 && now_us().saturating_sub(last) < LIVE_US;
    camera_live_when(installed, mnk, rs, recent, cached_radial_wheel_active())
}

/// The motion since the last hand-out; repeated for the second camera that
/// asks within [`BLEND_US`]. Motion gathered while the camera was not asked
/// for (menus, the map) is dropped, so the view does not jump afterwards.
fn take_motion(block: usize) -> (f32, f32) {
    let now = now_us();
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    if block != latch.block && latch.block != 0 && now.saturating_sub(latch.us) < BLEND_US {
        return (latch.dx, latch.dy);
    }
    let dx = CAM_DX.swap(0, Ordering::AcqRel);
    let dy = CAM_DY.swap(0, Ordering::AcqRel);
    let stale = last == 0 || now.saturating_sub(last) >= LIVE_US;
    let [dx, dy] = if stale {
        latch.smoother.clear();
        [0.0, 0.0]
    } else {
        latch.smoother.step(*SMOOTH, [dx, dy], now.saturating_sub(last))
    };
    (latch.block, latch.us, latch.dx, latch.dy) = (block, now, dx, dy);
    (dx, dy)
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the mouse look hook (mousehook)");
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    if !mouse::mouse_captured()
        || !mouse::mnk_enabled()
        || !crate::modules::gameinput::maps_keys_active()
    {
        clear_motion();
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active() || mouse::right_stick_mouse_active() {
        clear_motion();
        return;
    }
    let (dx, dy) = take_motion(block as usize);
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = *CAMERA_SENS * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        // SAFETY: `block` is the live `LookInputBlock` whose callee just
        // filled `+0x00..+0x38`; `base + ENGINE_TIME_MS` lies inside mapped `.data`.
        unsafe {
            let zoom_x = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
            let zoom_y = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
            let sx = if zoom_x.is_finite() && (0.02..=2.0).contains(&zoom_x) { zoom_x } else { 1.0 };
            let sy = if zoom_y.is_finite() && (0.02..=2.0).contains(&zoom_y) { zoom_y } else { 1.0 };
            // Z up, right handed: the mouse right (+dx) turns clockwise
            // (-heading), the mouse up (-dy) raises the pitch.
            let dh = -dx * sens * sx;
            let dp = if invert_y { dy } else { -dy } * sens * sy;
            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            heading_ptr.write_unaligned(if cur_h.is_finite() { cur_h + dh } else { dh });
            pitch_ptr.write_unaligned(if cur_p.is_finite() { cur_p + dp } else { dp });
            // The block's "looked lately" fields, as a stick that moved.
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// Whether the HUD component `hash` is shown, from the HUD manager's sorted
/// table (`count` entries at `entries`).
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: `BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
            {
                return false;
            }
            return hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
        }
    }
    false
}

/// Places the look hook when `LARP_MOUSE_CAMERA=direct` and the image is
/// build 1.0.2.1 (its hook's prologue matches).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if !*WANTED {
        return;
    }
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        tracing::warn!(
            ?found,
            "mouse camera: the title's look function differs (another build?): the mouse stays on the right stick"
        );
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no direct camera (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
            radians_per_count = *CAMERA_SENS,
            "mouse camera: direct 1:1 camera hook installed (LARP_MOUSE_CAMERA=direct)"
        ),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "mouse camera: hook not placed; the mouse stays on the right stick");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{Smooth, Smoother, parse_direct_camera};

    #[test]
    fn the_smoothing_switch_reads_its_values() {
        assert_eq!(Smooth::parse(None), Smooth::Auto);
        assert_eq!(Smooth::parse(Some(" AUTO ")), Smooth::Auto);
        assert_eq!(Smooth::parse(Some("off")), Smooth::Off);
        assert_eq!(Smooth::parse(Some("0")), Smooth::Off);
        assert_eq!(Smooth::parse(Some("1.0")), Smooth::Off);
        assert_eq!(Smooth::parse(Some("0.5")), Smooth::Fixed(0.5));
        assert_eq!(Smooth::parse(Some("0.1")), Smooth::Auto);
    }

    /// A slow pan of uneven counts comes out even, and over the pan and its
    /// stop the camera gets exactly the counts the mouse moved.
    #[test]
    fn a_slow_pan_is_evened_and_nothing_is_lost() {
        let mut s = Smoother::default();
        let raw = [1, 0, 2, 1, 0, 2, 1, 1, 0, 2];
        let mut given = 0.0f32;
        let mut out = Vec::new();
        for &r in &raw {
            let [x, _] = s.step(Smooth::Auto, [r, 0], 16_000);
            given += x;
            out.push(x);
        }
        for _ in 0..40 {
            given += s.step(Smooth::Auto, [0, 0], 16_000)[0];
        }
        assert!((given - raw.iter().sum::<i32>() as f32).abs() < 1e-3, "{given}");
        assert_eq!(s, Smoother::default());
        // No hand-out during the pan is 0 (the raw counts were, three times).
        assert!(out.iter().all(|&x| x > 0.0), "{out:?}");
    }

    /// A reversal and a fast flick are given whole at once; off gives the raw
    /// counts.
    #[test]
    fn reversals_and_flicks_are_at_once() {
        let mut s = Smoother::default();
        s.step(Smooth::Auto, [3, 0], 16_000);
        let [x, _] = s.step(Smooth::Auto, [-2, 0], 16_000);
        assert!(x < 0.0 && (x - (-2.0 + 3.0 * 0.22)).abs() < 0.05, "{x}");
        let mut s = Smoother::default();
        assert_eq!(s.step(Smooth::Auto, [40, -30], 16_000), [40.0, -30.0]);
        let mut s = Smoother::default();
        assert_eq!(s.step(Smooth::Off, [1, 2], 16_000), [1.0, 2.0]);
    }

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn camera_live_tracks_live_controls_mode_switches() {
        use crate::modules::gameinput::mouse::{
            ControlsMode, lock_controls_mode_for_test, mnk_enabled, set_controls_mode_live,
        };

        let _guard = lock_controls_mode_for_test();
        set_controls_mode_live(ControlsMode::Pad);
        assert!(!super::camera_live_when(true, mnk_enabled(), false, true, false));

        set_controls_mode_live(ControlsMode::Mnk);
        assert!(super::camera_live_when(true, mnk_enabled(), false, true, false));
        assert!(!super::camera_live_when(true, mnk_enabled(), false, true, true));

        set_controls_mode_live(ControlsMode::Auto);
        assert!(super::camera_live_when(true, mnk_enabled(), false, true, false));
        assert!(!super::camera_live_when(true, mnk_enabled(), true, true, false));
    }
}

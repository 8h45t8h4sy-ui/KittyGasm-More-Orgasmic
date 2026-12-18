//! The new look's rows for what the layer reads at its start from
//! elsewhere than the settings file: the start options kept in the menu's
//! own file (read by `larp run` before the title starts, the environment
//! and the command line going first), the mouse and camera lines of
//! `controls.ini` (read by `crate::modules::gameinput`), and NVIDIA's
//! shader heap (read at the start, set by `larp nv-profile` as
//! Administrator).

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use super::State;
use super::menu;

/// Where a start option is kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Store {
    /// The menu's own file, by its key.
    Menu,
    /// `controls.ini`, by its key.
    Controls,
    /// `bin\dlssnr\dlssnr-amd.ini` (live DLSS 5 Neural Rendering settings).
    NrIni,
}

/// A row the layer takes at its next start.
pub(super) struct Start {
    pub(super) key: &'static str,
    pub(super) store: Store,
    /// Its values as kept and the message key of each one's name (or the
    /// name itself when it has no key); the first is the default.
    pub(super) values: &'static [(&'static str, &'static str)],
    /// The variable or option of the command line that goes first.
    pub(super) first: Option<&'static str>,
}

const OFF_ON: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on")];
const ON_OFF: &[(&str, &str)] = &[("1", "menu.choice.on"), ("0", "menu.choice.off")];

/// Every start option, by its key in `LAYOUT` (`+key`).
pub(super) const STARTS: &[Start] = &[
    Start {
        key: "vehicle_auto_center",
        store: Store::Controls,
        values: &[("1", "menu.choice.on"), ("auto", "menu.choice.auto"), ("0", "menu.choice.off")],
        first: Some("LARP_VEHICLE_AUTO_CENTER"),
    },
    Start {
        key: "sensitivity",
        store: Store::Controls,
        values: &[("1", "1"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1.25", "1.25"), ("1.5", "1.5"), ("2", "2"), ("3", "3")],
        first: Some("LARP_MOUSE_SENS"),
    },
    Start { key: "invert_y", store: Store::Controls, values: OFF_ON, first: Some("LARP_MOUSE_INVERT_Y") },
    Start { key: "wheel_invert", store: Store::Controls, values: OFF_ON, first: Some("LARP_WHEEL_SCROLL_INVERT") },
    Start {
        key: "controls",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("mnk", "look.controls.mnk"), ("pad", "look.controls.pad")],
        first: Some("LARP_CONTROLS"),
    },
    Start {
        key: "prompts",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("xbox", "Xbox"), ("playstation", "PlayStation"), ("keys", "look.prompts.keys")],
        first: Some("LARP_PROMPTS"),
    },
    Start {
        key: "ds_triggers",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LARP_DS_TRIGGERS"),
    },
    Start {
        key: "ds_trigger_strength",
        store: Store::Menu,
        values: &[
            ("strong", "look.intensity.strong"),
            ("medium", "look.intensity.medium"),
            ("weak", "look.intensity.weak"),
            ("off", "menu.choice.off"),
        ],
        first: Some("LARP_DS_TRIGGER_STRENGTH"),
    },
    Start {
        key: "ds_lightbar",
        store: Store::Menu,
        values: &[
            ("dynamic", "look.lightbar.dynamic"),
            ("off", "menu.choice.off"),
            ("blue", "look.lightbar.blue"),
            ("red", "look.lightbar.red"),
            ("amber", "look.lightbar.amber"),
            ("magenta", "look.lightbar.magenta"),
            ("white", "look.lightbar.white"),
        ],
        first: Some("LARP_DS_LIGHTBAR"),
    },
    Start {
        key: "ds_haptics",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LARP_DS_HAPTICS"),
    },
    Start {
        key: "haptics_gain",
        store: Store::Menu,
        values: &[
            ("8", "+8 dB"),
            ("0", "0 dB"),
            ("4", "+4 dB"),
            ("6", "+6 dB"),
            ("10", "+10 dB"),
            ("12", "+12 dB"),
            ("14", "+14 dB"),
            ("16", "+16 dB"),
            ("18", "+18 dB"),
            ("20", "+20 dB (PS5)"),
        ],
        first: Some("LARP_HAPTICS_GAIN_DB"),
    },
    Start {
        key: "xess_fg",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("2", "2x"), ("3", "3x"), ("4", "4x")],
        first: Some("LARP_XESS_FG"),
    },
    Start { key: "mfg_unlocker", store: Store::Menu, values: OFF_ON, first: Some("LARP_MFG_UNLOCKER") },
    Start {
        key: "fg_backend",
        store: Store::Menu,
        values: &[("ngx", "look.fg_backend.larp"), ("streamline", "Streamline")],
        first: Some("LARP_FG_BACKEND"),
    },
    Start {
        key: "perf_overlay",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("mini", "look.perf.small"), ("1", "look.perf.medium")],
        first: Some("LARP_PERF_OVERLAY"),
    },
    Start { key: "advisor", store: Store::Menu, values: ON_OFF, first: Some("LARP_NO_ADVISOR") },
    Start {
        key: "panel_style",
        store: Store::Menu,
        values: &[("sleek", "Sleek Bar"), ("full", "Full Panel")],
        first: Some("LARP_PANEL_STYLE"),
    },
    Start {
        key: "panel_shown",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("1", "menu.choice.on")],
        first: None,
    },
    Start {
        key: "panel_scale",
        store: Store::Menu,
        values: &[("50", "50%"), ("60", "60%"), ("70", "70%"), ("80", "80%"), ("90", "90%"), ("100", "100%"), ("110", "110%"), ("120", "120%"), ("130", "130%"), ("140", "140%"), ("150", "150%")],
        first: Some("LARP_PANEL_SCALE"),
    },
    Start {
        key: "panel_corner",
        store: Store::Menu,
        values: &[
            ("top-left", "look.corner.top_left"),
            ("top-right", "look.corner.top_right"),
            ("bottom-left", "look.corner.bottom_left"),
            ("bottom-right", "look.corner.bottom_right"),
        ],
        first: Some("LARP_PANEL_CORNER"),
    },
    Start {
        key: "panel_opacity",
        store: Store::Menu,
        values: &[("50", "50%"), ("0", "0%"), ("25", "25%"), ("75", "75%"), ("100", "100%")],
        first: Some("LARP_PANEL_OPACITY"),
    },
    Start {
        key: "panel_color",
        store: Store::Menu,
        values: &[("black", "look.color.black"), ("plum", "look.color.plum"), ("graphite", "look.color.graphite"), ("navy", "look.color.navy"), ("petrol", "look.color.petrol"), ("forest", "look.color.forest"), ("wine", "look.color.wine"), ("violet", "look.color.violet"), ("brown", "look.color.brown"), ("midnight", "look.color.midnight")],
        first: Some("LARP_PANEL_COLOR"),
    },
    Start { key: "panel_small_detail", store: Store::Menu, values: ON_OFF, first: Some("LARP_PANEL_SMALL_DETAIL") },
    Start {
        key: "display_mode",
        store: Store::Menu,
        values: &[("windowed", "look.display.windowed"), ("borderless", "look.display.borderless")],
        first: Some("LARP_DISPLAY_MODE"),
    },
    Start { key: "stretch", store: Store::Menu, values: OFF_ON, first: Some("LARP_STRETCH") },
    Start {
        key: "stream_budget",
        store: Store::Menu,
        values: &[("", "menu.value.default"), ("2000", "2000 MB"), ("3000", "3000 MB"), ("4000", "4000 MB"), ("5000", "5000 MB"), ("6000", "6000 MB")],
        first: Some("--stream-budget"),
    },
    Start {
        key: "card_budget",
        store: Store::Menu,
        values: &[("", "menu.value.default"), ("4096", "4096 MB"), ("6144", "6144 MB"), ("8192", "8192 MB"), ("10240", "10240 MB"), ("12288", "12288 MB")],
        first: Some("--card-budget"),
    },
    Start {
        key: "preload_threads",
        store: Store::Menu,
        values: &[
            ("", "menu.value.default"),
            ("2", "2"),
            ("4", "4"),
            ("6", "6"),
            ("8", "8"),
            ("10", "10"),
            ("12", "12"),
            ("16", "16"),
        ],
        first: Some("LARP_PRELOAD_THREADS"),
    },
    Start {
        key: "graphics_preset",
        store: Store::Menu,
        values: &[
            ("smooth", "Smooth (1% Lows)"),
            ("balanced", "Balanced (Quality)"),
            ("visuals", "Max Visuals"),
            ("max_fps", "Max FPS"),
            ("series_x", "Xbox Series X Level"),
            ("series_s", "Xbox Series S Level"),
            ("restore", "Restore Previous"),
        ],
        first: None,
    },
    Start {
        key: "water_preset",
        store: Store::Menu,
        values: &[
            ("default", "Console Stock Default"),
            ("high", "High + Native Water 4"),
            ("ultra", "Ultra (Heavier VRAM)"),
        ],
        first: None,
    },
    Start {
        key: "nr_enabled",
        store: Store::NrIni,
        values: ON_OFF,
        first: None,
    },
    Start {
        key: "nr_style",
        store: Store::NrIni,
        values: &[("0", "Standard"), ("1", "Natural"), ("2", "Cinematic")],
        first: None,
    },
    Start {
        key: "nr_intensity",
        store: Store::NrIni,
        values: &[
            ("0.50", "0.50"),
            ("0.75", "0.75"),
            ("1.00", "1.00"),
            ("1.15", "1.15"),
            ("1.25", "1.25"),
            ("1.50", "1.50"),
            ("1.75", "1.75"),
            ("2.00", "2.00"),
        ],
        first: None,
    },
    Start {
        key: "nr_structure",
        store: Store::NrIni,
        values: &[
            ("0.50", "0.50"),
            ("0.75", "0.75"),
            ("1.00", "1.00"),
            ("1.15", "1.15"),
            ("1.25", "1.25"),
            ("1.50", "1.50"),
        ],
        first: None,
    },
    Start {
        key: "nr_tone",
        store: Store::NrIni,
        values: &[
            ("0.00", "0.00"),
            ("0.20", "0.20"),
            ("0.40", "0.40"),
            ("0.60", "0.60"),
            ("0.80", "0.80"),
            ("1.00", "1.00"),
        ],
        first: None,
    },
    Start {
        key: "nr_skin",
        store: Store::NrIni,
        values: &[
            ("0.25", "Soft (0.25)"),
            ("0.50", "Natural (0.50)"),
            ("-1.00", "Match Scene"),
        ],
        first: None,
    },
    Start {
        key: "nr_color",
        store: Store::NrIni,
        values: &[
            ("0.75", "0.75"),
            ("0.85", "0.85"),
            ("0.95", "0.95"),
            ("1.00", "1.00"),
            ("1.15", "1.15"),
        ],
        first: None,
    },
    Start {
        key: "nr_scale",
        store: Store::NrIni,
        values: &[
            ("0.65", "65% (Fastest)"),
            ("0.75", "75% (Balanced)"),
            ("0.85", "85% (Sharp)"),
            ("1.00", "100% (Full)"),
        ],
        first: None,
    },
];

pub(super) fn start(key: &str) -> Option<usize> {
    STARTS.iter().position(|s| s.key == key)
}

/// A value's name as shown.
pub(super) fn name(text: &'static str) -> &'static str {
    larp_core::i18n::lookup(text).unwrap_or(text)
}

/// The `controls.ini` the layer reads: the first of its places that is
/// there (as `crate::modules::gameinput` looks), else one beside larp.exe.
fn controls_path() -> &'static PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let mut places = Vec::new();
        if let Ok(p) = std::env::var("LARP_CONTROLS_INI")
            && !p.trim().is_empty()
        {
            places.push(PathBuf::from(p.trim()));
        }
        let exe = std::env::current_exe().ok();
        if let Some(root) = exe.as_deref().and_then(|e| e.parent()).and_then(|p| p.parent()) {
            places.push(root.join("controls.ini"));
            places.push(root.join("data").join("7952987A").join("controls.ini"));
        }
        let beside = exe.as_deref().and_then(|e| e.parent()).map(|b| b.join("controls.ini"));
        places.extend(beside.clone());
        if let Ok(cwd) = std::env::current_dir() {
            places.push(cwd.join("controls.ini"));
        }
        places.into_iter().find(|p| p.is_file()).or(beside).unwrap_or_else(|| PathBuf::from("controls.ini"))
    })
}

fn controls_value(key: &str) -> Option<String> {
    controls_value_at(controls_path(), key)
}

/// `key`'s value in the `controls.ini` at `path`, decoded as the game reads
/// it (UTF-16 or a code page too).
fn controls_value_at(path: &std::path::Path, key: &str) -> Option<String> {
    controls_value_in(&crate::modules::gameinput::mouse::decode_controls(&std::fs::read(path).ok()?), key)
}

/// `key`'s value in a `controls.ini` text as the game reads it
/// (`crate::modules::gameinput::mouse`): its last line, empty values and a
/// byte order mark skipped.
fn controls_value_in(text: &str, key: &str) -> Option<String> {
    crate::modules::gameinput::mouse::parse_ini_text(text).remove(&key.to_ascii_lowercase())
}

/// `key = to` in `controls.ini`, its other lines kept.
fn set_controls_value(key: &str, to: &str) -> std::io::Result<()> {
    set_controls_value_at(&controls_path(), key, to)
}

/// `key = to` in the `controls.ini` at `path`, decoded as the game reads it
/// (UTF-16 or a code page too). A file that is there but cannot be read is
/// left as it is: written from nothing, it would lose every other line.
fn set_controls_value_at(path: &std::path::Path, key: &str, to: &str) -> std::io::Result<()> {
    let text = match std::fs::read(path) {
        Ok(bytes) => crate::modules::gameinput::mouse::decode_controls(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "controls.ini not read, so not written");
            return Err(e);
        }
    };
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            let k = l.split([';', '#']).next().unwrap_or("").split_once('=').map(|(k, _)| k.trim().to_owned());
            // (A byte order mark before the first key is kept, not taken as part of it.)
            if k.is_some_and(|k| k.trim_start_matches('\u{FEFF}').eq_ignore_ascii_case(key)) {
                found = true;
                let bom = if l.starts_with('\u{FEFF}') { "\u{FEFF}" } else { "" };
                format!("{bom}{key} = {to}")
            } else {
                l.to_owned()
            }
        })
        .collect();
    if !found {
        out.push(format!("{key} = {to}"));
    }
    std::fs::write(path, out.join("\r\n") + "\r\n")
}

/// The index of a start option's value as kept (0, the default, when not kept).
pub(super) fn current(s: &State, i: usize) -> usize {
    let o = &STARTS[i];
    if o.key == "panel_shown" {
        // (What shows now: F9 toggles the chosen style on/off.)
        return usize::from(larp_gpu::overlay::perf::size() != larp_gpu::overlay::perf::Size::Off);
    }
    if o.key == "panel_style" {
        return usize::from(larp_gpu::overlay::perf::preferred() == larp_gpu::overlay::perf::Size::Medium);
    }
    if o.key == "controls" {
        // Always reflect the live active input mode (auto / mnk / pad), whether set by the launcher or switched in F10.
        let live = crate::modules::gameinput::mouse::controls_mode().as_str();
        return o.values.iter().position(|(v, _)| *v == live).unwrap_or(0);
    }
    if o.key == "xess_fg" && fixed(i)
        && let Ok(env) = std::env::var("LARP_XESS_FG")
    {
        let trimmed = env.trim().trim_end_matches(['x', 'X']);
        if let Some(pos) = o.values.iter().position(|(v, _)| *v == trimmed) {
            return pos;
        }
    }
    if o.key == "preload_threads" && fixed(i)
        && let Ok(env) = std::env::var("LARP_PRELOAD_THREADS")
    {
        let trimmed = env.trim();
        if let Some(pos) = o.values.iter().position(|(v, _)| *v == trimmed) {
            return pos;
        }
    }
    if o.key == "nr_enabled" {
        return usize::from(!larp_gpu::nr::live_enabled());
    }
    if o.store == Store::NrIni {
        if let Some(raw) = nr_ini_value(o.key) {
            if let Some(pos) = o.values.iter().position(|(v, _)| *v == raw) {
                return pos;
            }
            if let Ok(target) = raw.trim().parse::<f32>()
                && let Some((pos, _)) = o
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (v, _))| v.parse::<f32>().ok().map(|f| (idx, (f - target).abs())))
                    .min_by(|a, b| a.1.total_cmp(&b.1))
            {
                return pos;
            }
        }
        return default_of(o);
    }
    let kept = match o.store {
        Store::Menu => menu::value(s, o.key),
        Store::Controls => controls_value(o.key),
        Store::NrIni => None,
    };
    kept.and_then(|k| o.values.iter().position(|(v, _)| *v == k)).unwrap_or_else(|| default_of(o))
}

/// The value an option has when the file has none: the first, but for the panels' size, whose
/// default (100 %) is in the middle so that smaller sizes come before it.
fn default_of(o: &Start) -> usize {
    match o.key {
        "panel_scale" => o.values.iter().position(|(v, _)| *v == "100").unwrap_or(0),
        "nr_intensity" | "nr_structure" | "nr_color" | "nr_scale" => {
            o.values.iter().position(|(v, _)| *v == "1.00").unwrap_or(0)
        }
        _ => 0,
    }
}

/// Whether what goes first (the environment, the command line) fixes the option.
pub(super) fn fixed(i: usize) -> bool {
    // `controls` and `panel_style` switch live in F10 even when passed via env vars.
    if matches!(STARTS[i].key, "controls" | "panel_style") {
        return false;
    }
    match STARTS[i].first {
        Some(first) if first.starts_with("--") => std::env::args().any(|a| a == first || a.starts_with(&format!("{first}="))),
        Some(var) => {
            // `launch.ps1` writes `LARP_XESS_FG='0'` when XeSS is off in the launcher; treat `'0'`
            // as unset so the F10 menu can still enable XeSS without being locked out.
            let active = std::env::var_os(var).is_some_and(|v| {
                !v.is_empty() && !(STARTS[i].key == "xess_fg" && v == "0")
            });
            active && !SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).contains(&var)
        }
        None => false,
    }
}

/// The variables `larp run` set from the menu's file (not fixed by the user).
static SET_BY_MENU: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Notes that `var` was set from the menu's file at the start.
pub fn set_by_menu(var: &'static str) {
    SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).push(var);
}

/// A start option set to its value `to` and kept.
pub(super) fn set(s: &mut State, i: usize, to: usize) {
    let o = &STARTS[i];
    let value = o.values[to].0;
    if o.key == "graphics_preset" {
        apply_graphics_preset(s, value);
        return;
    }
    if o.key == "water_preset" {
        apply_water_preset(s, value);
        return;
    }
    if o.key == "panel_shown" {
        // Toggle the preferred F9 bar on/off live (not persisted as on/off; style is persisted by `panel_style`).
        let target = if to == 0 {
            larp_gpu::overlay::perf::Size::Off
        } else {
            larp_gpu::overlay::perf::preferred()
        };
        larp_gpu::overlay::perf::set_size(target);
        println!("settings       menu: panel_shown -> {}", name(o.values[to].1));
        return;
    }
    if o.key == "nr_enabled" {
        larp_gpu::nr::set_live_enabled(value == "1");
        println!("settings       menu: nr_enabled -> {}", name(o.values[to].1));
        return;
    }
    match o.store {
        Store::Menu => menu::set_value(s, o.key, (to != default_of(o) && !value.is_empty()).then_some(value)),
        Store::Controls => {
            if let Err(e) = set_controls_value(o.key, value) {
                println!("settings       menu: controls.ini not written ({e})");
            }
        }
        Store::NrIni => {
            if let Err(e) = set_nr_ini_value(o.key, value) {
                println!("settings       menu: dlssnr-amd.ini not written ({e})");
            } else {
                println!("settings       menu: {} -> {} (live)", o.key, name(o.values[to].1));
            }
            return;
        }
    }
    if o.key == "controls" {
        let mode = crate::modules::gameinput::mouse::ControlsMode::parse(value)
            .unwrap_or(crate::modules::gameinput::mouse::ControlsMode::Auto);
        crate::modules::gameinput::mouse::set_controls_mode_live(mode);
        println!(
            "settings       menu: controls -> {} (live; button icons update on restart)",
            name(o.values[to].1)
        );
        return;
    }
    if o.key == "panel_style" {
        let style = if value == "full" {
            larp_gpu::overlay::perf::Size::Medium
        } else {
            larp_gpu::overlay::perf::Size::Small
        };
        larp_gpu::overlay::perf::set_preferred(style);
        println!("settings       menu: panel_style -> {}", name(o.values[to].1));
        return;
    }
    if o.key.starts_with("panel_") {
        // At once: the panels read it at their next painting.
        larp_gpu::overlay::panels::set(o.key, value);
        println!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if o.key == "ds_trigger_strength" {
        crate::modules::gameinput::set_dualsense_trigger_intensity(value);
        println!("settings       menu: ds_trigger_strength -> {}", name(o.values[to].1));
        return;
    }
    if o.key == "ds_lightbar" {
        crate::modules::gameinput::set_dualsense_lightbar((value != "dynamic").then_some(value));
        println!("settings       menu: ds_lightbar -> {}", name(o.values[to].1));
        return;
    }
    if o.key == "ds_haptics" {
        let now = crate::modules::gameinput::set_dualsense_haptics(value);
        println!(
            "settings       menu: ds_haptics -> {}{}",
            name(o.values[to].1),
            if now { "" } else { " at the next start" }
        );
        return;
    }
    if o.key == "haptics_gain" {
        if let Ok(db) = value.parse::<f32>() {
            crate::modules::gameinput::set_dualsense_haptics_gain_db(db);
        }
        println!("settings       menu: haptics_gain -> {}", name(o.values[to].1));
        return;
    }
    if o.key == "display_mode" {
        // Also at once, as Alt+Enter does.
        let now = larp_gpu::set_borderless(value == "borderless");
        println!("settings       menu: display_mode -> {}{}", name(o.values[to].1), if now { "" } else { " at the next start" });
        return;
    }
    println!("settings       menu: {} at the next start -> {}", o.key, name(o.values[to].1));
}

/// Alt+Enter switched the window (`larp_gpu::on_alt_enter`): the display
/// mode is kept as the menu's row keeps it, so the row shows what is on the
/// screen and the next start opens in it. Nothing is kept while the
/// environment or the command line fixes the option, as it goes first at the
/// next start anyway.
pub(super) fn alt_enter_switched(s: &mut State, borderless: bool) {
    let Some(i) = STARTS.iter().position(|o| o.key == "display_mode") else {
        return;
    };
    if fixed(i) {
        return;
    }
    let o = &STARTS[i];
    let wanted = if borderless { "borderless" } else { "windowed" };
    let to = o.values.iter().position(|(v, _)| *v == wanted).unwrap_or(0);
    if current(s, i) == to {
        return;
    }
    menu::set_value(s, o.key, (to != 0).then_some(o.values[to].0));
    println!("settings       Alt+Enter: display_mode -> {} (kept for the next start)", name(o.values[to].1));
}

const PRESET_SMOOTH: &[(&str, &str)] = &[
    ("upscaler_mode", "quality"),
    ("reflection_quality", "default"),
    ("water_lighting_quality", "default"),
    ("water_simulation_quality", "default"),
    ("water_surface_wave_sim_quality", "default"),
    ("water_tessellation_quality", "default"),
    ("water_reflection_res_x", "default"),
    ("water_reflection_res_y", "default"),
    ("volumetrics_quality", "medium"),
    ("local_shadow_quality", "medium"),
    ("small_cull_threshold", "1"),
];

const PRESET_BALANCED: &[(&str, &str)] = &[
    ("upscaler_mode", "quality"),
    ("reflection_quality", "default"),
    ("water_lighting_quality", "default"),
    ("water_simulation_quality", "default"),
    ("water_surface_wave_sim_quality", "default"),
    ("water_tessellation_quality", "default"),
    ("water_reflection_res_x", "default"),
    ("water_reflection_res_y", "default"),
    ("volumetrics_quality", "default"),
    ("local_shadow_quality", "default"),
    ("small_cull_threshold", "default"),
];

const PRESET_VISUALS: &[(&str, &str)] = &[
    ("upscaler_mode", "ultra quality"),
    ("reflection_quality", "high"),
    ("water_lighting_quality", "high"),
    ("water_simulation_quality", "high"),
    ("water_surface_wave_sim_quality", "high"),
    ("water_tessellation_quality", "high"),
    ("water_reflection_res_x", "1024"),
    ("water_reflection_res_y", "512"),
    ("volumetrics_quality", "default"),
    ("local_shadow_quality", "default"),
    ("small_cull_threshold", "default"),
];

const PRESET_MAX_FPS: &[(&str, &str)] = &[
    ("upscaler_mode", "performance"),
    ("texture_detail", "1 level down"),
    ("reflection_quality", "low"),
    ("water_lighting_quality", "low"),
    ("water_simulation_quality", "low"),
    ("water_surface_wave_sim_quality", "low"),
    ("water_tessellation_quality", "low"),
    ("volumetrics_quality", "low"),
    ("local_shadow_quality", "low"),
    ("small_cull_threshold", "2"),
];

const PRESET_ALL_KEYS: &[&str] = &[
    "upscaler_mode",
    "texture_detail",
    "reflection_quality",
    "water_lighting_quality",
    "water_simulation_quality",
    "water_surface_wave_sim_quality",
    "water_tessellation_quality",
    "water_reflection_res_x",
    "water_reflection_res_y",
    "volumetrics_quality",
    "local_shadow_quality",
    "small_cull_threshold",
];

const PERFORMANCE_BACKUP_MARKER: &str = "performance_preset_backup";

fn performance_backup_key(key: &str) -> String {
    format!("{PERFORMANCE_BACKUP_MARKER}_{key}")
}

pub(super) fn performance_backup_available(s: &State) -> bool {
    menu::value(s, PERFORMANCE_BACKUP_MARKER).as_deref() == Some("1")
}

/// The title's settings a console level puts back to the console's own values: every
/// field of the untested page (the title fills them in for the console it runs as), but
/// not the title's frame-rate goal and queue switches, which are not graphics.
const CONSOLE_LEVEL_KEEPS: &[&str] =
    &["desired_fps", "graphics_quality_preset", "async_compute_enabled", "transfer_queues_enabled"];

fn console_level_keys(s: &State) -> Vec<&'static str> {
    s.opts
        .iter()
        .map(|o| o.def)
        .filter(|d| {
            d.page == larp_game::settings::Page::Untested
                && matches!(d.target, larp_game::settings::Target::Field { .. })
                && !CONSOLE_LEVEL_KEEPS.contains(&d.key)
        })
        .map(|d| d.key)
        .chain(["texture_detail"])
        .collect()
}

/// The menu file's key of the console choice before any preset.
const CONSOLE_BACKUP_KEY: &str = "performance_preset_backup_console";

/// Keeps `key`'s value before the first preset that changes it, once.
fn back_up(s: &mut State, key: &str) {
    let backup = performance_backup_key(key);
    if menu::value(s, &backup).is_some() {
        return;
    }
    if let Some(opt) = s.opts.iter().find(|o| o.def.key == key) {
        let previous = opt.wanted.map_or_else(|| "default".to_owned(), |i| opt.def.choices[i].text.to_owned());
        menu::set_value(s, &backup, Some(&previous));
    }
}

/// Every key a preset may change, for [`restore_performance_preset`].
fn backup_keys(s: &State) -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = PRESET_ALL_KEYS.to_vec();
    for key in console_level_keys(s) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// The Xbox Series X or Series S level: the console chosen for the next start, and every
/// graphics setting of the title back to default, which is the value the title sets for
/// the console it runs as. Resolution, upscaler and the layer's own options stay.
fn apply_console_level(s: &mut State, series_s: bool) {
    let label = if series_s { "Xbox Series S Level" } else { "Xbox Series X Level" };
    let keys = console_level_keys(s);
    for &key in &keys {
        back_up(s, key);
    }
    if menu::value(s, CONSOLE_BACKUP_KEY).is_none() {
        let was = if menu::series_s(s) { "series-s" } else { "series-x" };
        menu::set_value(s, CONSOLE_BACKUP_KEY, Some(was));
    }
    menu::set_value(s, PERFORMANCE_BACKUP_MARKER, Some("1"));
    let targets: Vec<(usize, super::Pick)> = keys
        .iter()
        .filter_map(|&key| {
            let index = s.opts.iter().position(|o| o.def.key == key)?;
            let opt = &s.opts[index];
            if opt.env.is_some() {
                return None;
            }
            Some((index, super::parse(opt.def, "default")?))
        })
        .collect();
    for (index, value) in targets {
        menu::change(s, index, value);
    }
    let restart = series_s != menu::series_s(s);
    let console_note = if menu::console_fixed() {
        " (the console is fixed by the command line)"
    } else {
        if restart {
            menu::switch_console(s);
        }
        if restart { "; the console changes at the next start" } else { "" }
    };
    menu::set_value(s, "graphics_preset", Some(if series_s { "series_s" } else { "series_x" }));
    s.menu.note = Some(format!("Applied preset: {label}{console_note}"));
}

/// Apply one of the live gamer graphics presets (`smooth`, `balanced`,
/// `visuals`, `max_fps`, or `restore`), saving previous values on first use.
pub(super) fn apply_graphics_preset(s: &mut State, preset: &str) {
    if preset == "restore" {
        restore_performance_preset(s);
        return;
    }
    if matches!(preset, "series_x" | "series_s") {
        apply_console_level(s, preset == "series_s");
        return;
    }
    let (label, pairs): (&str, &[(&str, &str)]) = match preset {
        "smooth" => ("Smooth (1% Lows)", PRESET_SMOOTH),
        "balanced" => ("Balanced (Quality)", PRESET_BALANCED),
        "visuals" => ("Max Visuals", PRESET_VISUALS),
        "max_fps" => ("Max FPS", PRESET_MAX_FPS),
        _ => return,
    };

    let targets: Vec<(usize, &str, super::Pick)> = pairs
        .iter()
        .filter_map(|&(key, value)| {
            let index = s.opts.iter().position(|o| o.def.key == key)?;
            let opt = &s.opts[index];
            if opt.env.is_some() {
                return None;
            }
            Some((index, key, super::parse(opt.def, value)?))
        })
        .collect();

    if targets.is_empty() {
        s.menu.note = Some(larp_core::i18n::text("look.preset.performance.fixed").to_owned());
        return;
    }

    for &key in PRESET_ALL_KEYS {
        back_up(s, key);
    }
    menu::set_value(s, PERFORMANCE_BACKUP_MARKER, Some("1"));

    for (index, _, value) in targets {
        menu::change(s, index, value);
    }
    menu::set_value(s, "graphics_preset", Some(preset));
    s.menu.note = Some(format!("Applied preset: {label}"));
}

const WATER_PRESET_DEFAULT: &[(&str, &str)] = &[
    ("reflection_quality", "default"),
    ("water_quality", "default"),
    ("water_lighting_quality", "default"),
    ("water_simulation_quality", "default"),
    ("water_surface_wave_sim_quality", "default"),
    ("water_tessellation_quality", "default"),
    ("water_reflection_ssr", "default"),
    ("water_reflection_res_x", "default"),
    ("water_reflection_res_y", "default"),
];

const WATER_PRESET_HIGH: &[(&str, &str)] = &[
    ("reflection_quality", "high"),
    ("water_quality", "default"),
    ("water_lighting_quality", "high"),
    ("water_simulation_quality", "high"),
    ("water_surface_wave_sim_quality", "high"),
    ("water_tessellation_quality", "high"),
    ("water_reflection_ssr", "on"),
    ("water_reflection_res_x", "1024"),
    ("water_reflection_res_y", "512"),
];

const WATER_PRESET_ULTRA: &[(&str, &str)] = &[
    ("reflection_quality", "ultra"),
    ("water_quality", "ultra"),
    ("water_lighting_quality", "ultra"),
    ("water_simulation_quality", "ultra"),
    ("water_surface_wave_sim_quality", "ultra"),
    ("water_tessellation_quality", "ultra"),
    ("water_reflection_ssr", "on"),
    ("water_reflection_res_x", "2048"),
    ("water_reflection_res_y", "1024"),
];

/// Apply one of the Water & Reflections presets (`default`, `high`, `ultra`) live from F10.
pub(super) fn apply_water_preset(s: &mut State, preset: &str) {
    let (label, pairs): (&str, &[(&str, &str)]) = match preset {
        "high" => ("High + Native Water 4", WATER_PRESET_HIGH),
        "ultra" => ("Ultra (Heavier VRAM)", WATER_PRESET_ULTRA),
        _ => ("Console Stock Default", WATER_PRESET_DEFAULT),
    };
    let targets: Vec<(usize, super::Pick)> = pairs
        .iter()
        .filter_map(|&(key, value)| {
            let index = s.opts.iter().position(|o| o.def.key == key)?;
            let opt = &s.opts[index];
            if opt.env.is_some() {
                return None;
            }
            Some((index, super::parse(opt.def, value)?))
        })
        .collect();
    for (index, value) in targets {
        menu::change(s, index, value);
    }
    menu::set_value(s, "water_preset", Some(preset));
    s.menu.note = Some(format!("Water & Reflections: {label}"));
}

/// Restore the exact values captured before the first preset application.
pub(super) fn restore_performance_preset(s: &mut State) {
    if !performance_backup_available(s) {
        s.menu.note = Some(larp_core::i18n::text("look.preset.performance.no_backup").to_owned());
        return;
    }

    let keys = backup_keys(s);
    let previous: Vec<(usize, super::Pick)> = keys
        .iter()
        .filter_map(|&key| {
            let value = menu::value(s, &performance_backup_key(key))?;
            let index = s.opts.iter().position(|o| o.def.key == key)?;
            Some((index, super::parse(s.opts[index].def, &value)?))
        })
        .collect();

    for (index, value) in previous {
        menu::change(s, index, value);
    }
    for &key in &keys {
        menu::set_value(s, &performance_backup_key(key), None);
    }
    if let Some(was) = menu::value(s, CONSOLE_BACKUP_KEY) {
        if !menu::console_fixed() && (was == "series-s") != menu::series_s(s) {
            menu::switch_console(s);
        }
        menu::set_value(s, CONSOLE_BACKUP_KEY, None);
    }
    menu::set_value(s, PERFORMANCE_BACKUP_MARKER, None);
    menu::set_value(s, "graphics_preset", None);
    s.menu.note = Some(larp_core::i18n::text("look.preset.performance.restored").to_owned());
}

// ---------------------------------------------------------- dlssnr-amd.ini

/// Maps our F10 `nr_*` key to `(dlssnr_section_key, renodx_section_key)`.
fn nr_ini_keys(key: &str) -> Option<(&'static str, &'static str)> {
    match key {
        "nr_style" => Some(("Style", "NRStyle")),
        "nr_intensity" => Some(("Intensity", "NRIntensity")),
        "nr_structure" => Some(("LocalStructure", "NRLocalStructure")),
        "nr_tone" => Some(("LocalTone", "NRLocalTone")),
        "nr_skin" => Some(("SkinStructure", "NRSkinStructure")),
        "nr_color" => Some(("ColourStrength", "NRColorStrength")),
        "nr_scale" => Some(("WorkingScale", "NRResolutionScale")),
        _ => None,
    }
}

/// Reads `target_key` inside `[target_section]` (case-insensitive) from `dlssnr-amd.ini` text.
fn ini_read_section_key(text: &str, target_section: &str, target_key: &str) -> Option<String> {
    let mut section = String::new();
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{FEFF}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[')
            && let Some(name) = rest.strip_suffix(']')
        {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if section != target_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(target_key)
        {
            let v = v.split([';', '#']).next().unwrap_or("").trim();
            if !v.is_empty() {
                found = Some(v.to_owned());
            }
        }
    }
    found
}

/// Replaces (or inserts before the next section) `target_key = value` inside `[target_section]`,
/// preserving all surrounding comments, blank lines, and formatting.
fn ini_set_section_key(text: &str, target_section: &str, target_key: &str, value: &str, spaced: bool) -> String {
    let sep = if spaced { " = " } else { "=" };
    let new_line = format!("{target_key}{sep}{value}");
    let mut out: Vec<String> = Vec::new();
    let mut section = String::new();
    let mut saw_section = false;
    let mut replaced = false;
    for raw in text.lines() {
        let stripped = raw.trim_end_matches('\r');
        let line = stripped.trim().trim_start_matches('\u{FEFF}');
        if let Some(rest) = line.strip_prefix('[')
            && let Some(name) = rest.strip_suffix(']')
        {
            if section == target_section && !replaced {
                out.push(new_line.clone());
                replaced = true;
            }
            section = name.trim().to_ascii_lowercase();
            if section == target_section {
                saw_section = true;
            }
            out.push(stripped.to_owned());
            continue;
        }
        if section == target_section
            && !line.is_empty()
            && !line.starts_with(';')
            && !line.starts_with('#')
            && let Some((k, _)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(target_key)
        {
            if !replaced {
                out.push(new_line.clone());
                replaced = true;
            }
            continue;
        }
        out.push(stripped.to_owned());
    }
    if saw_section && !replaced {
        out.push(new_line);
    }
    out.join("\r\n") + "\r\n"
}

fn nr_ini_value_in(text: &str, key: &str) -> Option<String> {
    let (dlss_key, reno_key) = nr_ini_keys(key)?;
    let reno_on = ini_read_section_key(text, "renodx", "Enabled")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"));
    if reno_on {
        ini_read_section_key(text, "renodx", reno_key)
            .or_else(|| ini_read_section_key(text, "dlssnr", dlss_key))
    } else {
        ini_read_section_key(text, "dlssnr", dlss_key)
    }
}

fn nr_ini_value(key: &str) -> Option<String> {
    let path = larp_gpu::nr::ini_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    nr_ini_value_in(&text, key)
}

fn nr_ini_update_text(text: &str, key: &str, value: &str) -> String {
    let Some((dlss_key, reno_key)) = nr_ini_keys(key) else {
        return text.to_owned();
    };
    let mut updated = ini_set_section_key(text, "dlssnr", dlss_key, value, false);
    // Clamp NRColorStrength to 1.00 in [RenoDX] (its range is 0..1 while [DlssNr] accepts 0..4).
    let reno_val = if key == "nr_color" && value.parse::<f32>().is_ok_and(|f| f > 1.0) {
        "1.00"
    } else {
        value
    };
    updated = ini_set_section_key(&updated, "renodx", reno_key, reno_val, true);
    // Ensure AutoMask is on whenever a dedicated skin structure value is picked.
    if key == "nr_skin" && value != "-1.00" {
        updated = ini_set_section_key(&updated, "dlssnr", "AutoMask", "true", false);
        updated = ini_set_section_key(&updated, "renodx", "NRAutoMask", "1", true);
    }
    updated
}

fn set_nr_ini_value(key: &str, value: &str) -> std::io::Result<()> {
    let Some(path) = larp_gpu::nr::ini_path() else {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "LARP_NR not set"));
    };
    let text = std::fs::read_to_string(&path)?;
    let updated = nr_ini_update_text(&text, key, value);
    std::fs::write(&path, updated)
}

// ---------------------------------------------------------------- restart

/// Starts larp again with the same command line and cleanly suspends + ends
/// this run via [`crate::modules::lifecycle::end_title`] + `relaunch_without_env`
/// (saving the pipeline cache, releasing pads, and letting the fresh process
/// wait for this one to exit before touching D3D12 or game files). The
/// variables `larp run` set from the menu's file are left out, so the new
/// run reads that file again. False if our executable path is unknown.
pub(super) fn restart() -> bool {
    if std::env::current_exe().is_err() {
        return false;
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let removed: Vec<&'static str> = SET_BY_MENU
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    println!("settings       menu: restarting cleanly");
    crate::modules::lifecycle::end_title(
        "F10 menu restart",
        Box::new(move || crate::modules::lifecycle::relaunch_without_env(args, removed)),
    );
    true
}

// ------------------------------------------------------------ shader heap

/// NVIDIA's shader heap for larp.exe as read at the start: none if it
/// could not be read (no NVIDIA driver), else the profile's size in MiB
/// (none: the driver's default, 512).
static HEAP: Mutex<Option<Option<u32>>> = Mutex::new(None);

/// The shader heap as `larp run` read it at the start; said in the log, as
/// device-removed reports need it (the driver's 512 MiB default is a known
/// cause of 0x887A0005, #2925).
pub fn shader_heap_is(read: Option<Option<u32>>) {
    if let Some(line) = heap_line(read) {
        println!("nvidia         {line}");
    }
    *HEAP.lock().unwrap_or_else(|e| e.into_inner()) = read;
}

/// The log's line for the heap read at the start (`None`: no NVIDIA driver,
/// nothing to say).
fn heap_line(read: Option<Option<u32>>) -> Option<String> {
    Some(match read? {
        None => "shader heap: 512 MiB, the driver's default (`larp nv-profile` raises it)".to_owned(),
        Some(mb) => format!("shader heap: {mb} MiB, from the driver profile"),
    })
}

pub(super) fn heap() -> Option<Option<u32>> {
    *HEAP.lock().unwrap_or_else(|e| e.into_inner())
}

/// The sizes `larp nv-profile` sets.
pub(super) const HEAPS: [u32; 2] = [1024, 2048];

/// The heap's size asked of `larp nv-profile` in this run, if any.
static ASKED: Mutex<Option<u32>> = Mutex::new(None);

pub(super) fn asked() -> Option<u32> {
    *ASKED.lock().unwrap_or_else(|e| e.into_inner())
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

/// Runs `larp nv-profile --mb <mb>` as Administrator (Windows asks first)
/// for larp.exe and the title's executable. True if it was started.
pub(super) fn set_heap(mb: u32) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut params = format!("nv-profile --mb {mb}");
    // `larp run <title exe> ...`: the title's executable by its name.
    if let Some(title) = std::env::args().nth(2).as_deref().and_then(|a| std::path::Path::new(a).file_name().map(|n| n.to_string_lossy().into_owned()))
        && title.to_ascii_lowercase().ends_with(".exe")
    {
        params.push_str(&format!(" --exe \"{title}\""));
    }
    let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(&params));
    // SAFETY: zero-ended strings that live through the call; no window.
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), 0) };
    let started = r > 32;
    if started {
        *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(mb);
    }
    println!("settings       menu: shader heap {mb} MiB {}", if started { "asked as Administrator" } else { "not asked (refused)" });
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heap's size reaches the log at the start (#2925), and nothing is
    /// said without an NVIDIA driver.
    #[test]
    fn heap_line_says_the_size_and_nothing_without_an_nvidia_driver() {
        assert_eq!(heap_line(None), None);
        assert_eq!(
            heap_line(Some(None)).as_deref(),
            Some("shader heap: 512 MiB, the driver's default (`larp nv-profile` raises it)")
        );
        assert_eq!(heap_line(Some(Some(2048))).as_deref(), Some("shader heap: 2048 MiB, from the driver profile"));
    }

    /// A start option toggled in a UTF-16 controls.ini (PowerShell 5's `>`)
    /// changes its line and keeps the others, instead of writing a file of
    /// that one line.
    #[test]
    fn a_toggle_in_a_utf16_controls_ini_keeps_its_other_lines() {
        let dir = std::env::temp_dir().join(format!("larp-extra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("controls.ini");
        let text = "jump = E\r\nkeyboard_driving = 0\r\nsensitivity = 2\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, bytes).expect("the file written");
        set_controls_value_at(&path, "keyboard_driving", "1").expect("written");
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            after,
            "jump = E\r\nkeyboard_driving = 1\r\nsensitivity = 2\r\n"
        );
    }

    /// A missing controls.ini is made with the one line; one that is there
    /// but cannot be read (here a folder by that name) is not written over.
    #[test]
    fn a_controls_ini_that_cannot_be_read_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("larp-extra-unread-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder.ini")).expect("a scratch folder");
        let missing = dir.join("missing.ini");
        set_controls_value_at(&missing, "keyboard_driving", "1").expect("made");
        let made = std::fs::read_to_string(&missing).unwrap_or_default();
        let refused = set_controls_value_at(&dir.join("folder.ini"), "keyboard_driving", "1");
        let still_a_folder = dir.join("folder.ini").is_dir();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(made, "keyboard_driving = 1\r\n");
        assert!(refused.is_err());
        assert!(still_a_folder);
    }

    #[test]
    fn graphics_presets_only_use_known_settings_and_valid_values() {
        for pairs in [PRESET_SMOOTH, PRESET_BALANCED, PRESET_VISUALS, PRESET_MAX_FPS] {
            for &(key, value) in pairs {
                let setting = larp_game::settings::SETTINGS
                    .iter()
                    .find(|setting| setting.key == key)
                    .unwrap_or_else(|| panic!("unknown preset key {key}"));
                assert!(
                    PRESET_ALL_KEYS.contains(&key),
                    "{key} must be listed in PRESET_ALL_KEYS for backup/restore"
                );
                assert!(super::super::parse(setting, value).is_some(), "{key} must accept {value}");
            }
        }
    }

    #[test]
    fn a_console_level_puts_the_graphics_back_to_the_consoles_own_and_restore_undoes_it() {
        if menu::console_fixed() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("larp-extra-console-level-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let opts = larp_game::settings::SETTINGS
            .iter()
            .map(|def| super::super::Opt {
                def,
                wanted: None,
                running: None,
                queued: None,
                staged: false,
                title: None,
                env: None,
            })
            .collect();
        let mut s = State {
            path: dir.join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts,
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let at = |s: &State, key: &str| s.opts.iter().position(|o| o.def.key == key).expect(key);
        let (shadows, fps) = (at(&s, "local_shadow_quality"), at(&s, "desired_fps"));
        let unlock = at(&s, "unlock_untested");
        menu::change(&mut s, unlock, Some(1));
        menu::change(&mut s, shadows, Some(1));
        menu::change(&mut s, fps, Some(0));
        let was_s = menu::series_s(&s);
        apply_console_level(&mut s, !was_s);
        assert_eq!(s.opts[shadows].wanted, None, "a graphics setting back to the console's own");
        assert_eq!(s.opts[fps].wanted, Some(0), "the frame-rate goal is not graphics and stays");
        assert_eq!(menu::series_s(&s), !was_s, "the console for the next start");
        restore_performance_preset(&mut s);
        assert_eq!(s.opts[shadows].wanted, Some(1), "restore brings the setting back");
        assert_eq!(menu::series_s(&s), was_s, "restore brings the console back");
        assert!(!performance_backup_available(&s));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch_state(name: &str) -> State {
        let dir = std::env::temp_dir().join(format!("larp-extra-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let opts = larp_game::settings::SETTINGS
            .iter()
            .map(|def| super::super::Opt {
                def,
                wanted: None,
                running: None,
                queued: None,
                staged: false,
                title: None,
                env: None,
            })
            .collect();
        State {
            path: dir.join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts,
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        }
    }

    #[test]
    fn untested_settings_stay_locked_until_unlocked_and_go_back_when_locked_again() {
        let mut s = scratch_state("untested-lock");
        let at = |s: &State, key: &str| s.opts.iter().position(|o| o.def.key == key).expect(key);
        let (shadows, unlock, hdr) = (at(&s, "local_shadow_quality"), at(&s, "unlock_untested"), at(&s, "hdr"));
        let untested = |s: &State| s.opts.iter().filter(|o| o.def.page == larp_game::settings::Page::Untested).count();
        assert!(untested(&s) >= 80, "the untested page has its settings");
        // Locked (the default): a change is refused, and the row is locked.
        assert!(super::super::untested_locked(&s.opts, shadows));
        menu::change(&mut s, shadows, Some(1));
        assert_eq!(s.opts[shadows].wanted, None, "locked, the setting stays at the title's value");
        // The settings of the picture page are not held by the lock.
        assert!(!super::super::untested_locked(&s.opts, hdr));
        // Unlocked, it changes.
        menu::change(&mut s, unlock, Some(1));
        assert!(!super::super::untested_locked(&s.opts, shadows));
        menu::change(&mut s, shadows, Some(1));
        assert_eq!(s.opts[shadows].wanted, Some(1));
        // Locked again, every one of them goes back to the title's value.
        menu::change(&mut s, unlock, None);
        assert_eq!(s.opts[shadows].wanted, None, "locked again, it is back at the title's value");
        assert!(s.opts.iter().filter(|o| o.def.page == larp_game::settings::Page::Untested).all(|o| o.wanted.is_none()));
        assert!(!s.file.text().contains("local_shadow_quality = medium"), "and the file says default");
    }

    #[test]
    fn a_value_the_launcher_wrote_for_a_locked_setting_is_kept_and_applied() {
        let mut s = scratch_state("untested-profile");
        s.file = super::super::file::File::parse("[untested]\nlocal_shadow_quality = medium\n");
        let at = |s: &State, key: &str| s.opts.iter().position(|o| o.def.key == key).expect(key);
        let (shadows, hdr) = (at(&s, "local_shadow_quality"), at(&s, "hdr"));
        // As `load` leaves it: the file's value is the option's value, though the page is locked.
        s.opts[shadows].wanted = super::super::parse(s.opts[shadows].def, "medium").expect("a value");
        s.opts[shadows].running = s.opts[shadows].wanted;
        assert!(super::super::untested_locked(&s.opts, shadows));
        assert!(s.opts[shadows].written().is_some(), "locked, the profile's value still goes to the title");
        // Locked, the menu cannot change it, and saving another setting keeps it in the file.
        let kept = s.opts[shadows].wanted;
        menu::change(&mut s, shadows, Some(3));
        assert_eq!(s.opts[shadows].wanted, kept);
        menu::change(&mut s, hdr, Some(1));
        assert!(s.file.text().contains("local_shadow_quality = medium"), "{}", s.file.text());
        // Unlocked and locked again, it goes back to the title's own value.
        let unlock = at(&s, "unlock_untested");
        menu::change(&mut s, unlock, Some(1));
        menu::change(&mut s, unlock, None);
        assert_eq!(s.opts[shadows].wanted, None);
    }

    #[test]
    fn locking_again_restores_the_active_profiles_values_and_default_for_the_rest() {
        let mut s = scratch_state("untested-baseline");
        let baseline = "[untested]\nlocal_shadow_quality = medium\nbogus_key = high\nlighting_quality = nonsense\n";
        std::fs::write(s.path.with_file_name(larp_game::settings::PROFILE_BASELINE_FILE), baseline).expect("a baseline");
        let at = |s: &State, key: &str| s.opts.iter().position(|o| o.def.key == key).expect(key);
        let (shadows, particles, lighting, unlock) = (
            at(&s, "local_shadow_quality"),
            at(&s, "particle_quality"),
            at(&s, "lighting_quality"),
            at(&s, "unlock_untested"),
        );
        let medium = super::super::parse(s.opts[shadows].def, "medium").expect("a value");
        menu::change(&mut s, unlock, Some(1));
        menu::change(&mut s, shadows, Some(0));
        menu::change(&mut s, particles, Some(1));
        menu::change(&mut s, lighting, Some(1));
        menu::change(&mut s, unlock, None);
        assert_eq!(s.opts[shadows].wanted, medium, "the profile's value is back");
        assert_eq!(s.opts[particles].wanted, None, "a setting the profile leaves out is at the title's value");
        assert_eq!(s.opts[lighting].wanted, None, "a value the setting does not take is the title's value");
        assert!(s.file.text().contains("local_shadow_quality = medium"), "{}", s.file.text());
        // A tried value is not kept either: it was only tried while unlocked.
        menu::change(&mut s, unlock, Some(1));
        menu::change(&mut s, shadows, Some(1));
        std::fs::remove_file(s.path.with_file_name(larp_game::settings::PROFILE_BASELINE_FILE)).expect("remove");
        menu::change(&mut s, unlock, None);
        assert_eq!(s.opts[shadows].wanted, None, "no profile active: the title's own value");
        let _ = std::fs::remove_dir_all(s.path.parent().expect("a folder"));
    }

    #[test]
    fn every_console_level_setting_takes_default() {
        let keys: Vec<&str> = larp_game::settings::SETTINGS
            .iter()
            .filter(|d| {
                d.page == larp_game::settings::Page::Untested
                    && matches!(d.target, larp_game::settings::Target::Field { .. })
                    && !CONSOLE_LEVEL_KEEPS.contains(&d.key)
            })
            .map(|d| d.key)
            .collect();
        assert!(keys.contains(&"directional_shadow_quality") && keys.contains(&"rt_local_shadows"));
        for key in CONSOLE_LEVEL_KEEPS {
            assert!(larp_game::settings::SETTINGS.iter().any(|d| d.key == *key), "unknown kept key {key}");
        }
        for key in keys.iter().copied().chain(["texture_detail"]) {
            let def = larp_game::settings::SETTINGS.iter().find(|d| d.key == key).expect(key);
            assert!(super::super::parse(def, "default").is_some(), "{key} must accept default");
        }
    }

    /// Alt+Enter keeps the mode it switched to in the menu's file, the way
    /// the menu's row does: borderless written, windowed (the default) taken
    /// out, and a switch to what is already kept writes nothing.
    #[test]
    fn alt_enter_keeps_the_display_mode_for_the_next_start() {
        if fixed(STARTS.iter().position(|o| o.key == "display_mode").expect("display_mode")) {
            return; // LARP_DISPLAY_MODE set where the tests run: the option is fixed
        }
        let dir = std::env::temp_dir().join(format!("larp-extra-alt-enter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let mut s = State {
            path: dir.join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts: Vec::new(),
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let kept = |s: &State| menu::value(s, "display_mode");
        alt_enter_switched(&mut s, true);
        let after_on = kept(&s);
        let file_on = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap_or_default();
        alt_enter_switched(&mut s, true);
        let after_again = kept(&s);
        alt_enter_switched(&mut s, false);
        let after_off = kept(&s);
        let file_off = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after_on.as_deref(), Some("borderless"));
        assert!(file_on.contains("display_mode = borderless"), "{file_on:?}");
        assert_eq!(after_again.as_deref(), Some("borderless"));
        assert_eq!(after_off, None);
        assert!(!file_off.contains("display_mode"), "{file_off:?}");
    }

    #[test]
    fn every_start_option_has_a_default_first_and_distinct_values() {
        for o in STARTS {
            let mut seen: Vec<&str> = Vec::new();
            for (v, _) in o.values {
                assert!(!seen.contains(v), "{}: {v} twice", o.key);
                seen.push(v);
            }
        }
    }

    /// A start option's row reads a UTF-16 controls.ini, and a first key
    /// after a UTF-8 byte order mark, as the game does: the value in the
    /// file, not the default.
    #[test]
    fn a_row_reads_its_value_from_a_utf16_or_bom_controls_ini() {
        let dir = std::env::temp_dir().join(format!("larp-extra-read16-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let wide = dir.join("wide.ini");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("jump = E\r\nsensitivity = 2\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&wide, bytes).expect("the file written");
        let bom = dir.join("bom.ini");
        std::fs::write(&bom, "\u{FEFF}sensitivity = 1.5\r\njump = E\r\n").expect("the file written");
        let (from_wide, from_bom) = (controls_value_at(&wide, "sensitivity"), controls_value_at(&bom, "sensitivity"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_wide.as_deref(), Some("2"));
        assert_eq!(from_bom.as_deref(), Some("1.5"));
    }

    /// A key on the first line of a controls.ini saved as UTF-8 with a byte
    /// order mark is changed in place, not written a second time at the end.
    #[test]
    fn a_toggle_of_the_first_key_after_a_bom_changes_that_line() {
        let dir = std::env::temp_dir().join(format!("larp-extra-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("controls.ini");
        std::fs::write(&path, "\u{FEFF}sensitivity = 2\r\njump = E\r\n").expect("the file written");
        set_controls_value_at(&path, "sensitivity", "3").expect("written");
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after, "\u{FEFF}sensitivity = 3\r\njump = E\r\n");
    }

    #[test]
    fn a_controls_row_shows_the_value_the_game_reads() {
        // `crate::modules::gameinput::mouse` takes a key's last line, skips
        // empty values and a byte order mark; the row must show the same.
        let text = "\u{FEFF}sensitivity = 2\ninvert_y = 1\nINVERT_Y = 0\nwheel_invert = 1\nwheel_invert =\n";
        assert_eq!(controls_value_in(text, "sensitivity").as_deref(), Some("2"));
        assert_eq!(controls_value_in(text, "invert_y").as_deref(), Some("0"));
        assert_eq!(controls_value_in(text, "wheel_invert").as_deref(), Some("1"));
        assert_eq!(controls_value_in(text, "vehicle_auto_center"), None);
    }

    #[test]
    fn controls_option_is_never_locked_and_tracks_live_mode() {
        use crate::modules::gameinput::mouse::{ControlsMode, lock_controls_mode_for_test, set_controls_mode_live};

        let _guard = lock_controls_mode_for_test();
        let idx = STARTS.iter().position(|o| o.key == "controls").expect("controls start option");
        assert!(!fixed(idx), "controls must stay live-editable in F10 even when LARP_CONTROLS is set");

        let state = State {
            path: std::path::PathBuf::new(),
            file: super::super::file::File::parse(""),
            opts: Vec::new(),
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        set_controls_mode_live(ControlsMode::Auto);
        assert_eq!(STARTS[idx].values[current(&state, idx)].0, "auto");
        set_controls_mode_live(ControlsMode::Mnk);
        assert_eq!(STARTS[idx].values[current(&state, idx)].0, "mnk");
        set_controls_mode_live(ControlsMode::Pad);
        assert_eq!(STARTS[idx].values[current(&state, idx)].0, "pad");
    }

    #[test]
    fn nr_ini_reads_active_section_and_updates_both_dlssnr_and_renodx() {
        let sample = "\
[DlssNr]\r\n\
Style=0\r\n\
Intensity=1.000\r\n\
SkinStructure=-1.000\r\n\
AutoMask=false\r\n\
ColourStrength=1.000\r\n\
WorkingScale=1.000\r\n\
[RenoDX]\r\n\
Enabled = 1\r\n\
NRStyle = 2\r\n\
NRIntensity = 1.15\r\n\
NRSkinStructure = 0.25\r\n\
NRAutoMask = 0\r\n\
NRColorStrength = 0.85\r\n\
NRResolutionScale = 0.85\r\n";
        // With [RenoDX] Enabled = 1, reads RenoDX values.
        assert_eq!(nr_ini_value_in(sample, "nr_style").as_deref(), Some("2"));
        assert_eq!(nr_ini_value_in(sample, "nr_intensity").as_deref(), Some("1.15"));
        assert_eq!(nr_ini_value_in(sample, "nr_scale").as_deref(), Some("0.85"));

        // Updating nr_color = 1.15 updates [DlssNr] to 1.15 and clamps [RenoDX] to 1.00.
        let after_color = nr_ini_update_text(sample, "nr_color", "1.15");
        assert_eq!(ini_read_section_key(&after_color, "dlssnr", "ColourStrength").as_deref(), Some("1.15"));
        assert_eq!(ini_read_section_key(&after_color, "renodx", "NRColorStrength").as_deref(), Some("1.00"));

        // Updating nr_skin = 0.25 enables AutoMask in both sections.
        let after_skin = nr_ini_update_text(&after_color, "nr_skin", "0.25");
        assert_eq!(ini_read_section_key(&after_skin, "dlssnr", "AutoMask").as_deref(), Some("true"));
        assert_eq!(ini_read_section_key(&after_skin, "renodx", "NRAutoMask").as_deref(), Some("1"));
    }
}

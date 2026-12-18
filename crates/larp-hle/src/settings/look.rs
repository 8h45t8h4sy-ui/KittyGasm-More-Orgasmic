//! Unified modern F10 settings overlay: a floating dark-glass left drawer
//! over the live game (leaving the right half transparent so visual changes
//! show in real time) organized into 4 gamer-friendly pages: Performance,
//! Display, Graphics, and Controls.
//!
//! Painted on the CPU with GDI (Bahnschrift and Verdana) into a pixel buffer
//! only when something changes and alpha-blended over the game by
//! `larp_gpu::overlay`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use larp_game::settings::{Page, When};

use crate::modules::gameinput::mouse;

use super::State;
use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, UP};

/// Where the cursor is in the new look.
#[derive(Default)]
pub(super) struct Place {
    tab: usize,
    /// Per tab: the row picked (an index into the tab's rows).
    row: Vec<usize>,
    /// Asking whether to reset the tab's options to their defaults.
    pub(super) ask_reset: bool,
    /// Asking whether to apply or discard staged changes on Esc/B.
    pub(super) ask_close: bool,
    /// Choosing a value of the row from its list (Enter opened it): the
    /// value the cursor is on.
    pub(super) choosing: Option<usize>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pub(super) pad: bool,
}

/// A row of a page: a title setting or one of the layer's own controls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    Opt(usize),
    Console,
    See,
    /// The size of the overlay's text.
    Text,
    /// NVIDIA's shader heap.
    Heap,
    /// One of `super::extra::STARTS`.
    Start(usize),
    /// Writes every setting to one shareable file (upstream #1563).
    Export,
    /// Reads such a file back, picked in a file dialog (upstream #1563).
    Import,
    /// Starts the game again (two presses).
    Restart,
    /// Closes the game (two presses).
    Quit,
    /// Keyboard driving (takes effect after a restart).
    KeyboardDriving,
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
}

/// The 4 authored pages; `Graphics` (page index 2) is inserted automatically
/// from `Page::Untested` settings grouped into 5 tiered sections so the F10
/// overlay has 5 clean, single-purpose pages (`Performance`, `Display`,
/// `Graphics`, `Controls`, `System`).
const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    (
        "Performance",
        &[
            ("Quick Preset", &["+graphics_preset", "+water_preset"]),
            ("Upscaling", &["upscaler", "upscaler_mode", "wronggpu_sr", "scaling_mode", "upscaler_sharpening", "ray_reconstruction", "taa"]),
            ("DLSS 5 Neural Rendering", &["+nr_enabled", "+nr_style", "+nr_intensity", "+nr_structure", "+nr_tone", "+nr_skin", "+nr_color", "+nr_scale"]),
            ("Frames & Latency", &["frame_rate", "frame_generation", "frame_generator", "+xess_fg", "antilag2", "reflex", "+mfg_unlocker", "+fg_backend", "sync_interval"]),
            ("Memory & Streaming", &["texture_detail", "+stream_budget", "+card_budget", "+preload_threads", "*heap", "nvapi_cvv"]),
        ],
    ),
    (
        "Display",
        &[
            ("Window & Output", &["+display_mode", "resolution", "+stretch", "*console"]),
            ("Picture & World", &["exposure", "gamma", "hdr", "first_person", "first_person_fov", "weather_fix"]),
            ("Camera Effects", &["depth_of_field", "motion_blur", "motion_blur_limit", "motion_blur_scale", "vignette", "aim_vignette", "dark_edges"]),
            ("HUD", &["hud_scale", "hud_placement"]),
        ],
    ),
    (
        "Controls",
        &[
            ("Input & Prompts", &["+controls", "+prompts"]),
            ("Mouse & Camera", &["+sensitivity", "+invert_y", "+wheel_invert", "+vehicle_auto_center", "*keyboard_driving"]),
            ("DualSense", &["+ds_triggers", "+ds_trigger_strength", "+ds_lightbar", "+ds_haptics", "+haptics_gain"]),
        ],
    ),
    (
        "System",
        &[
            ("Performance Panel (F9)", &["+panel_shown", "+panel_style", "+panel_corner", "+panel_scale", "+panel_opacity", "+panel_color", "+panel_small_detail", "+advisor"]),
            ("Menu & Language", &["*see", "*text", "language"]),
            ("Profiles & Session", &["*export", "*import", "*restart", "*quit"]),
        ],
    ),
];

/// Sections inside the unified `Graphics` page for `Page::Untested` settings:
/// everyday visual settings first, niche LOD & engine internals tucked cleanly at the bottom.
const GRAPHICS_SECTIONS: [&str; 5] = [
    "Lighting & Reflections",
    "Shadows & Ray Tracing",
    "Water & Volumetrics",
    "World & Detail",
    "Advanced & LOD Distance",
];

/// Confirmed no-op title settings (no reader exists in the game binary): hidden
/// from the F10 UI to reduce clutter while remaining loadable from `settings.ini`.
fn hidden_untested(key: &str) -> bool {
    matches!(key, "desired_fps" | "graphics_quality_preset" | "texture_quality" | "sharpen_intensity")
}

/// Vendor-gated layout keys: hide NVIDIA-only options on non-NVIDIA GPUs and
/// AMD-only options on NVIDIA GPUs so players only see relevant controls.
fn hidden_for_vendor(key: &str, vendor_id: Option<u32>) -> bool {
    const AMD: u32 = 0x1002;
    const NVIDIA: u32 = 0x10de;
    let Some(vendor) = vendor_id else {
        return false;
    };
    let nvidia_only = matches!(key, "reflex" | "+mfg_unlocker" | "+fg_backend" | "*heap" | "nvapi_cvv");
    let amd_only = matches!(key, "antilag2");
    (nvidia_only && vendor != NVIDIA) || (amd_only && vendor == NVIDIA && vendor != AMD)
}

fn graphics_section(key: &str) -> usize {
    if key.starts_with("texture_distance_")
        || key.starts_with("tex_")
        || matches!(
            key,
            "texture_level_bias"
                | "texture_upgrades_a_frame"
                | "texture_streaming_quality"
                | "decoration_texture_shift"
                | "small_cull_threshold"
                | "async_compute_enabled"
                | "transfer_queues_enabled"
                | "vrs_enabled"
                | "map_msaa"
                | "lens_flares_screen_res_div_exponent"
                | "ssro_sample_count"
        )
    {
        4
    } else if key.contains("shadow") || key.starts_with("rt_") || key.starts_with("bvh") {
        1
    } else if key.starts_with("water") || key.starts_with("volumetrics") {
        2
    } else if key.contains("lod")
        || key.contains("texture")
        || key.starts_with("grass")
        || key.starts_with("tree")
        || key.starts_with("vehicle")
        || key.starts_with("people")
        || key.starts_with("ped")
        || key.starts_with("weapon")
        || key.starts_with("hair")
        || key.starts_with("fur")
        || key.starts_with("decal")
        || key.starts_with("damage")
        || key.starts_with("imposter")
        || key.starts_with("deepsurface")
        || key.starts_with("tessellation")
        || key.starts_with("pom_")
        || key.starts_with("timecycle")
    {
        3
    } else {
        0
    }
}

/// The 5 pages with every relevant option placed in one of them.
fn tabs(s: &State) -> Vec<Tab> {
    tabs_for_vendor(s, larp_gpu::adapter_vendor_id())
}

fn tabs_for_vendor(s: &State, vendor_id: Option<u32>) -> Vec<Tab> {
    let find = |key: &str| s.opts.iter().position(|o| o.def.key == key);
    let upscaling = upscaler_on(s);
    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            // Mark placed even if filtered out so hidden vendor/contextual
                            // options never leak back into a fallback "Other" section.
                            if !k.starts_with('*') && !k.starts_with('+')
                                && let Some(o) = find(k)
                            {
                                placed[o] = true;
                            }
                            if hidden_for_vendor(k, vendor_id) {
                                return None;
                            }
                            if k == "scaling_mode" && upscaling {
                                return None;
                            }
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if k == "*heap" {
                                return Some(Item::Heap);
                            }
                            if k == "*export" {
                                return Some(Item::Export);
                            }
                            if k == "*import" {
                                return Some(Item::Import);
                            }
                            if k == "*restart" {
                                return Some(Item::Restart);
                            }
                            if k == "*quit" {
                                return Some(Item::Quit);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                if key.starts_with("nr_") && !larp_gpu::nr::is_loaded() {
                                    return None;
                                }
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;
                            Some(Item::Opt(o))
                        })
                        .collect(),
                })
                .filter(|sec| !sec.items.is_empty())
                .collect(),
        })
        .collect();
    // Any future uncategorized tested options go under "Other" in Display.
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture && s.opts[o].def.target != larp_game::settings::Target::UnlockUntested)
        .map(Item::Opt)
        .collect();
    if let Some(display_tab) = tabs.get_mut(1) {
        display_tab.sections.push(Section { title: "Other", items: other });
    }
    // Group all untested/advanced graphics options into one tiered `Graphics` page
    // placed right after `Display` (index 2: Performance, Display, Graphics, Controls, System).
    let mut gfx: Vec<Vec<Item>> = vec![Vec::new(); GRAPHICS_SECTIONS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        if opt.def.page == Page::Untested && !hidden_untested(opt.def.key) {
            gfx[graphics_section(opt.def.key)].push(Item::Opt(o));
        }
    }
    let mut gfx_sections: Vec<Section> = GRAPHICS_SECTIONS
        .iter()
        .zip(gfx)
        .map(|(&title, items)| Section { title, items })
        .filter(|sec| !sec.items.is_empty())
        .collect();
    if !gfx_sections.is_empty() {
        if let Some(o) = s.opts.iter().position(|o| o.def.target == larp_game::settings::Target::UnlockUntested) {
            gfx_sections.insert(0, Section { title: "Experimental", items: vec![Item::Opt(o)] });
        }
        let insert_at = 2.min(tabs.len());
        tabs.insert(insert_at, Tab { name: "Graphics", sections: gfx_sections });
    }
    for t in &mut tabs {
        t.sections.retain(|s| !s.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    tabs
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    larp_core::i18n::lookup(key).unwrap_or(key)
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
/// How many values a row has and the index of the one it has, in the order
/// the help lists them; none for a row whose value is not chosen here.
fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    match *item {
        Item::Opt(o) if s.opts[o].env.is_none() && !super::untested_locked(&s.opts, o) => Some((s.opts[o].def.choices.len() + 1, menu::index(s.opts[o].wanted))),
        Item::Text => Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0))),
        Item::Heap => {
            let now = super::extra::asked().or(super::extra::heap().flatten());
            Some((super::extra::HEAPS.len(), super::extra::HEAPS.iter().position(|&mb| Some(mb) == now).unwrap_or(0)))
        }
        Item::Start(i) if !super::extra::fixed(i) => Some((super::extra::STARTS[i].values.len(), super::extra::current(s, i))),
        Item::See => Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0))),
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        _ => None,
    }
}

/// The row given its value `to`, an index as [`values_of`] counts.
fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Opt(o) => {
            if menu::index(s.opts[o].wanted) != to {
                menu::change(s, o, menu::pick(to));
            }
        }
        Item::Text => menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0)),
        Item::Heap => {
            let mb = super::extra::HEAPS[to];
            let now = super::extra::asked().or(super::extra::heap().flatten());
            if Some(mb) != now && !super::extra::set_heap(mb) {
                s.menu.note = Some(t("look.heap.refused").to_owned());
            }
        }
        Item::Start(i) => {
            if super::extra::STARTS[i].key == "graphics_preset" || super::extra::current(s, i) != to {
                super::extra::set(s, i, to);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::Export | Item::Import | Item::Restart | Item::Quit => {}
    }
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
pub(super) fn act_on(s: &mut State, act: u32) {
    let tabs = tabs(s);
    let n = tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
    let quit_armed = s.menu.note.as_deref() == Some(t("look.quit.again"));
    s.menu.note = None;
    // Unsaved staged changes confirmation on Esc/B: Enter/A applies, Esc/B discards, Space/X stays.
    if s.menu.look.ask_close {
        if act & CONFIRM != 0 {
            menu::close(s);
        } else if act & BACK != 0 {
            menu::close_discard(s);
        } else if act & RESET != 0 {
            s.menu.look.ask_close = false;
        }
        return;
    }
    // Reset the tab? Yes or no, nothing else.
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            for item in &list {
                if let Item::Opt(o) = *item
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }
    // Choosing from the row's list: up and down move, Enter takes, back leaves.
    if let Some(k) = s.menu.look.choosing {
        let Some((n, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        if act & UP != 0 {
            s.menu.look.choosing = Some((k + n - 1) % n);
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some((k + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.look.choosing = None;
            set_to(s, list[at], k);
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.look.row[tab] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.look.row[tab] = (at + 1) % list.len();
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((n, now)) = list.get(at).and_then(|i| values_of(s, i))
        && n > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        match list.get(at) {
            Some(Item::Export) => {
                if act & CONFIRM != 0 {
                    menu::apply_staged(s);
                    s.menu.note = Some(super::share::export(s));
                }
            }
            Some(Item::Import) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::start_import(s));
                }
            }
            Some(Item::Restart) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.restart.again").to_owned());
                    } else {
                        menu::apply_staged(s);
                        if super::extra::restart() {
                            menu::close(s);
                        } else {
                            s.menu.note = Some(t("look.restart.failed").to_owned());
                        }
                    }
                }
            }
            Some(Item::Quit) => {
                if act & CONFIRM != 0 {
                    if !quit_armed {
                        s.menu.note = Some(t("look.quit.again").to_owned());
                    } else {
                        menu::apply_staged(s);
                        menu::quit(s);
                    }
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0);
                let n = TEXTS.len();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0));
            }
            Some(Item::Heap) => {
                if act & RESET == 0 {
                    let now = super::extra::asked().or(super::extra::heap().flatten());
                    let to = match now {
                        Some(1024) if !back => 2048,
                        Some(2048) if back => 1024,
                        Some(mb @ (1024 | 2048)) => mb,
                        _ => if back { 2048 } else { 1024 },
                    };
                    if Some(to) != now && !super::extra::set_heap(to) {
                        s.menu.note = Some(t("look.heap.refused").to_owned());
                    }
                }
            }
            Some(&Item::Start(i)) if super::extra::STARTS[i].key == "graphics_preset" => {
                let n = super::extra::STARTS[i].values.len();
                let now = super::extra::current(s, i);
                if act & RESET != 0 {
                    super::extra::restore_performance_preset(s);
                } else {
                    let to = if back { (now + n - 1) % n } else { (now + 1) % n };
                    super::extra::set(s, i, to);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                s.menu.note = Some(t("look.start.fixed").to_owned());
            }
            Some(&Item::Start(i)) => {
                let n = super::extra::STARTS[i].values.len();
                let now = super::extra::current(s, i);
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                super::extra::set(s, i, to);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(&Item::Opt(o)) => match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
                Some(var) => s.menu.note = Some(larp_core::i18n::format("menu.note.fixed_by_env", &[&var])),
                None if act & RESET != 0 => menu::change(s, o, None),
                None => {
                    let count = s.opts[o].def.choices.len() + 1;
                    let now = menu::index(s.opts[o].wanted);
                    let next = if back { (now + count - 1) % count } else { (now + 1) % count };
                    menu::change(s, o, menu::pick(next));
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        if menu::staged_count(s) > 0 {
            s.menu.look.ask_close = true;
        } else {
            menu::close(s);
        }
    }
}

/// A row's control at the right of the list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    /// Off or on, as a switch.
    Switch(bool),
    /// One of a list: the value, its place ("2 / 5") and both arrows.
    Choice,
}

/// A line of the list as it is laid out.
#[derive(Clone)]
enum Line {
    Heading(String),
    Row { label: String, value: String, values: Vec<String>, control: Control, dim: bool, pending: bool, staged: bool },
}

/// Status badge shown beside the focused option in the info card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Badge {
    None,
    Live,
    OnClose,
    Restart,
    Locked,
}

/// What the picture shows, read from the state under its lock, so that the
/// painting (at the present) needs nothing of it.
#[derive(Clone)]
struct View {
    chinese: bool,
    title: String,
    tabs: Vec<String>,
    tab: usize,
    lines: Vec<Line>,
    picked: usize,
    help_title: String,
    help_text: String,
    badge: Badge,
    options: Vec<(String, bool)>,
    /// The option the cursor is on while a value is chosen from the list.
    pub(super) choosing: Option<usize>,
    notes: Vec<String>,
    foot_note: Option<String>,
    pad: bool,
    ask_reset: bool,
    ask_close: bool,
    staged_count: usize,
    see: u8,
    /// The text's own scale (letters and button prompts, not the layout).
    text: f32,
    words: Words,
}

/// The look's own words in the language shown.
#[derive(Clone)]
struct Words {
    options: String,
    buttons: [(String, char); 5],
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese { text.to_owned() } else { text.to_uppercase() }
}

/// The sizes of the new look's text: kept value, message key, scale (as Darner's).
const TEXTS: [(&str, &str, f32); 4] =
    [("small", "look.text.small", 1.0), ("medium", "look.text.medium", 1.12), ("large", "look.text.large", 1.25), ("xlarge", "look.text.xlarge", 1.4)];

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[0])
}

/// The name of the text size kept (`share`'s export).
pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

/// The names of the text sizes, the default first (`share`'s import).
pub(super) fn text_names() -> Vec<&'static str> {
    TEXTS.iter().map(|t| t.0).collect()
}

fn heap_name(mb: Option<u32>) -> String {
    match mb {
        Some(mb) => format!("{mb} MiB"),
        None => format!("512 MiB ({})", t("look.heap.driver_default")),
    }
}

fn console_name(series_s: bool) -> &'static str {
    if series_s { "Xbox Series S" } else { "Xbox Series X" }
}

fn view(s: &State) -> View {
    let chinese = larp_core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut pending_any = false;
    for section in &tabs[tab].sections {
        lines.push(Line::Heading(upper(t(section.title), chinese)));
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            lines.push(match *item {
                Item::Export => Line::Row {
                    label: t("look.share.export.label").to_owned(),
                    value: t("look.share.export.value").to_owned(),
                    values: vec![t("look.share.export.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    staged: false,
                },
                Item::Import => Line::Row {
                    label: t("look.share.import.label").to_owned(),
                    value: t("look.share.import.value").to_owned(),
                    values: vec![t("look.share.import.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    staged: false,
                },
                Item::Restart => {
                    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
                    let val = if armed {
                        "Press again to confirm".to_owned()
                    } else {
                        t("look.restart.value").to_owned()
                    };
                    Line::Row {
                        label: t("look.restart.label").to_owned(),
                        value: val.clone(),
                        values: vec![val],
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                        staged: armed,
                    }
                }
                Item::Quit => {
                    let quit_armed = s.menu.note.as_deref() == Some(t("look.quit.again"));
                    let val = if quit_armed {
                        "Press again to confirm".to_owned()
                    } else {
                        t("look.quit.value").to_owned()
                    };
                    Line::Row {
                        label: t("look.quit.label").to_owned(),
                        value: val.clone(),
                        values: vec![val],
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                        staged: quit_armed,
                    }
                }
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    let pending = on != crate::vehicle::keyboard_driving();
                    pending_any |= pending;
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending,
                        staged: false,
                    }
                }
                Item::Text => Line::Row {
                    label: t("look.text.label").to_owned(),
                    value: t(text_size(s).1).to_owned(),
                    values: TEXTS.iter().map(|x| t(x.1).to_owned()).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    staged: false,
                },
                Item::Heap => {
                    let read = super::extra::heap();
                    let pending = super::extra::asked().is_some_and(|a| Some(Some(a)) != read);
                    pending_any |= pending;
                    let shown = super::extra::asked().map(Some).or(read);
                    Line::Row {
                        label: t("look.heap.label").to_owned(),
                        value: shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name),
                        values: super::extra::HEAPS.iter().map(|&mb| heap_name(Some(mb))).collect(),
                        control: Control::Choice,
                        dim: read.is_none(),
                        pending,
                        staged: false,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let at = super::extra::current(s, i);
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> = o.values.iter().map(|v| super::extra::name(v.1).to_owned()).collect();
                    let off_on = o.values.len() == 2 && o.values.iter().all(|v| v.1.starts_with("menu.choice.o"));
                    let label = match o.key {
                        "graphics_preset" => "Graphics Preset".to_owned(),
                        "water_preset" => "Water & Reflections".to_owned(),
                        "panel_style" => "F9 Bar Style".to_owned(),
                        "panel_shown" => "F9 Overlay".to_owned(),
                        "nr_enabled" => "DLSS 5 NR (F6)".to_owned(),
                        "nr_style" => "NR Style".to_owned(),
                        "nr_intensity" => "NR Strength".to_owned(),
                        "nr_structure" => "NR Local Detail".to_owned(),
                        "nr_tone" => "NR Local Tone".to_owned(),
                        "nr_skin" => "NR Skin Protection".to_owned(),
                        "nr_color" => "NR Color Strength".to_owned(),
                        "nr_scale" => "NR Resolution Scale".to_owned(),
                        _ => t(&format!("look.start.{}.label", o.key)).to_owned(),
                    };
                    Line::Row {
                        label,
                        value: values[at].clone(),
                        control: if off_on { Control::Switch(o.values[at].0 == "1") } else { Control::Choice },
                        values,
                        dim: fixed,
                        pending: false,
                        staged: false,
                    }
                }
                Item::See => Line::Row {
                    label: t("look.see.label").to_owned(),
                    value: format!("{} %", menu::see(s)),
                    values: menu::SEES.iter().map(|v| format!("{v} %")).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    staged: false,
                },
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::console::current() == crate::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                        staged: false,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    let label = menu::setting_label(opt.def).to_owned();
                    match &opt.env {
                        Some((text, _)) => Line::Row {
                            label,
                            value: text.clone(),
                            values: vec![text.clone()],
                            control: Control::Choice,
                            dim: true,
                            pending: false,
                            staged: false,
                        },
                        None if super::untested_locked(&s.opts, o) => {
                            let text = opt.display_text(opt.wanted);
                            Line::Row {
                                label,
                                value: text.clone(),
                                values: vec![text],
                                control: Control::Choice,
                                dim: true,
                                pending: false,
                                staged: false,
                            }
                        }
                        None => {
                            let values: Vec<String> = std::iter::once(opt.display_text(None))
                                .chain((0..opt.def.choices.len()).map(|i| opt.display_text(Some(i))))
                                .collect();
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let control = match opt.wanted {
                                Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                _ => Control::Choice,
                            };
                            let pending = opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let values: Vec<String> = values.into_iter().enumerate().map(|(j, v)| with_size(s, opt, j.checked_sub(1), v)).collect();
                            let value = with_size(s, opt, opt.wanted, opt.display_text(opt.wanted));
                            Line::Row { label, value, values, control, dim: unused(s, opt), pending, staged: opt.staged }
                        }
                    }
                }
            });
        }
    }
    let (help_title, help_text, badge, options, notes) = match list.get(at) {
        Some(Item::Export) => (
            t("look.share.export.label").to_owned(),
            larp_core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
            Badge::None,
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Import) => (
            t("look.share.import.label").to_owned(),
            t("look.share.import.about").to_owned(),
            Badge::None,
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Restart) => (
            t("look.restart.label").to_owned(),
            t("look.restart.about").to_owned(),
            Badge::None,
            Vec::new(),
            Vec::new(),
        ),
        Some(Item::Quit) => (
            t("look.quit.label").to_owned(),
            t("look.quit.about").to_owned(),
            Badge::None,
            Vec::new(),
            Vec::new(),
        ),
        Some(Item::KeyboardDriving) => (
            t("controls.keyboard_driving.label").to_owned(),
            t("controls.about.keyboard_driving").to_owned(),
            Badge::Restart,
            vec![
                (t("menu.choice.off").to_owned(), !mouse::keyboard_driving_wanted()),
                (t("menu.choice.on").to_owned(), mouse::keyboard_driving_wanted()),
            ],
            Vec::new(),
        ),
        Some(Item::Text) => (
            t("look.text.label").to_owned(),
            t("look.text.about").to_owned(),
            Badge::Live,
            TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
            Vec::new(),
        ),
        Some(Item::Heap) => {
            let read = super::extra::heap();
            let mut notes = vec![t("look.heap.admin").to_owned()];
            if read.is_none() {
                notes.push(t("look.heap.unknown").to_owned());
            }
            if let Some(a) = super::extra::asked() {
                notes.push(format!("\t{}", larp_core::i18n::format("look.heap.asked", &[&heap_name(Some(a))])));
            }
            (
                t("look.heap.label").to_owned(),
                t("look.heap.about").to_owned(),
                Badge::Restart,
                super::extra::HEAPS.iter().map(|&mb| (heap_name(Some(mb)), read == Some(Some(mb)))).collect(),
                notes,
            )
        }
        Some(&Item::Start(i)) => {
            let o = &super::extra::STARTS[i];
            let at = super::extra::current(s, i);
            let is_live = matches!(
                o.key,
                "controls" | "display_mode" | "graphics_preset" | "water_preset" | "ds_trigger_strength" | "ds_lightbar" | "haptics_gain"
            ) || o.key.starts_with("panel_")
                || o.key.starts_with("nr_")
                || (o.key == "ds_haptics" && crate::modules::gameinput::dualsense_haptics_live());
            let is_fixed = super::extra::fixed(i);
            let badge = if is_fixed {
                Badge::Locked
            } else if is_live {
                Badge::Live
            } else {
                Badge::Restart
            };
            let mut notes = if is_live {
                Vec::new()
            } else {
                vec![t("look.console.next").to_owned()]
            };
            if is_fixed {
                notes.push(larp_core::i18n::format("look.start.fixed_by", &[&o.first.unwrap_or("")]));
            }
            let (label, about) = match o.key {
                "graphics_preset" => (
                    "Graphics Preset".to_owned(),
                    "Live 1-click presets tuned for frame pacing & 1% lows, or the Xbox Series X / Series S level: every graphics setting at the console's own value, and that console at the next start. Backs up your current settings so Restore Previous brings them right back.".to_owned(),
                ),
                "water_preset" => (
                    "Water & Reflections".to_owned(),
                    "Quick preset for water simulation, tessellation, SSR, and reflection resolution (Console Stock Default, High + Native Water 4, or Ultra). Applies live; fine-tune individual sliders in Graphics.".to_owned(),
                ),
                "panel_style" => (
                    "F9 Bar Style".to_owned(),
                    "Choose which overlay F9 toggles: Sleek Bar (compact FPS, ms, 1%, GPU & hotspot temps) or Full Panel (frame graph & VRAM breakdown). Saved across launches.".to_owned(),
                ),
                "panel_shown" => (
                    "F9 Overlay".to_owned(),
                    "Show or hide your chosen F9 performance overlay right now (same as pressing F9).".to_owned(),
                ),
                "nr_enabled" => (
                    "DLSS 5 NR (F6)".to_owned(),
                    "Toggle DLSS 5 Neural Rendering on or off live on the very next frame (same as pressing F6) with zero rebuild.".to_owned(),
                ),
                "nr_style" => (
                    "NR Style".to_owned(),
                    "Neural rendering look preset: Standard (balanced), Natural (subtle), or Cinematic (strongest relighting & depth). Applies live.".to_owned(),
                ),
                "nr_intensity" => (
                    "NR Strength".to_owned(),
                    "Overall strength of DLSS 5 neural relighting and enhancement (0.50–2.00). Applies live.".to_owned(),
                ),
                "nr_structure" => (
                    "NR Local Detail".to_owned(),
                    "Micro-detail and surface sharpness enhancement across materials, foliage, and architecture. Applies live.".to_owned(),
                ),
                "nr_tone" => (
                    "NR Local Tone".to_owned(),
                    "Local lighting contrast and depth punch added by the neural network. Applies live.".to_owned(),
                ),
                "nr_skin" => (
                    "NR Skin Protection".to_owned(),
                    "Keeps character faces natural using AutoMask instead of applying full scene sharpening to skin. Applies live.".to_owned(),
                ),
                "nr_color" => (
                    "NR Color Strength".to_owned(),
                    "Controls how strongly DLSS 5 shifts color saturation (0.85 tames Cinematic warmth on faces). Applies live.".to_owned(),
                ),
                "nr_scale" => (
                    "NR Resolution Scale".to_owned(),
                    "Internal resolution of the neural pass before edge-aware residual blending (75–85% saves ~40% GPU time while keeping sharpness). Rebuilds in ~1s.".to_owned(),
                ),
                _ => (
                    t(&format!("look.start.{}.label", o.key)).to_owned(),
                    t(&format!("look.start.{}.about", o.key)).to_owned(),
                ),
            };
            (
                label,
                about,
                badge,
                o.values.iter().enumerate().map(|(j, v)| (super::extra::name(v.1).to_owned(), j == at)).collect(),
                notes,
            )
        }
        Some(Item::See) => (
            t("look.see.label").to_owned(),
            "Adjust how transparent the F10 side panel is while the right half stays clear over gameplay.".to_owned(),
            Badge::Live,
            menu::SEES.iter().map(|&v| (format!("{v} %"), v == menu::see(s))).collect(),
            Vec::new(),
        ),
        Some(Item::Console) => {
            let chosen = menu::series_s(s);
            let running = crate::console::current() == crate::console::Console::SeriesS;
            let mut notes = vec![t("look.console.next").to_owned()];
            if menu::console_fixed() {
                notes.push(t("look.console.cli").to_owned());
            }
            notes.push(format!("\t{}", larp_core::i18n::format("menu.status.this_run", &[&console_name(running)])));
            (
                t("look.console.label").to_owned(),
                t("look.console.about").to_owned(),
                if menu::console_fixed() { Badge::Locked } else { Badge::Restart },
                vec![(console_words[0].clone(), !chosen), (console_words[1].clone(), chosen)],
                notes,
            )
        }
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            let layer = opt.def.target.layer_default().is_some();
            let short = larp_core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
            let shown = opt.display_text(None);
            let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
            let detail = shown.strip_prefix(short).map(str::trim).and_then(|d| d.strip_prefix('(')).and_then(|d| d.strip_suffix(')'));
            let default_text = match detail {
                Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                _ => whose.to_owned(),
            };
            let mut options = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];
            options.extend((0..opt.def.choices.len()).map(|i| (with_size(s, opt, Some(i), opt.display_text(Some(i))), opt.wanted == Some(i))));
            let mut notes = Vec::new();
            if matches!(opt.def.key, "scaling_mode" | "upscaler_mode") {
                let (w, h) = output_size(s);
                notes.push(larp_core::i18n::format("look.res.output", &[&format!("{w} × {h}")]));
                if unused(s, opt) {
                    notes.push(t(if opt.def.key == "scaling_mode" { "look.res.unused_upscaler" } else { "look.res.needs_upscaler" }).to_owned());
                }
            }
            let locked = super::untested_locked(&s.opts, o);
            if locked {
                notes.push(t("look.untested.locked").to_owned());
            }
            let badge = match (&opt.env, opt.def.env) {
                _ if locked => Badge::Locked,
                (Some((text, _)), Some(var)) => {
                    notes.push(larp_core::i18n::format("menu.effect.env", &[&var, text]));
                    Badge::Locked
                }
                _ => {
                    let when = opt.when(s.live);
                    let soon = matches!(when, When::Now | When::Reset);
                    let running = if opt.wanted != opt.running && !soon {
                        larp_core::i18n::format("menu.status.this_run", &[&opt.display_text(opt.running)])
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    if !running.is_empty() {
                        notes.push(format!("\t{running}"));
                    }
                    if soon {
                        if menu::defer_until_close(opt.def) { Badge::OnClose } else { Badge::Live }
                    } else {
                        Badge::Restart
                    }
                }
            };
            if s.manager.is_none() && opt.def.target.in_block() {
                notes.push(t("menu.status.no_hooks").to_owned());
            }
            (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned(), badge, options, notes)
        }
        None => (String::new(), String::new(), Badge::None, Vec::new(), Vec::new()),
    };
    let staged_count = menu::staged_count(s);
    let foot_note = match &s.menu.note {
        Some(note) => Some(note.clone()),
        None if staged_count > 0 => Some(if staged_count == 1 {
            "1 change staged — F10 apply · Esc discard".to_owned()
        } else {
            format!("{staged_count} changes staged — F10 apply · Esc discard")
        }),
        None if pending_any => Some(t("look.pending_restart").to_owned()),
        None => None,
    };
    View {
        chinese,
        title: "F10  SETTINGS".to_owned(),
        tabs: tabs.iter().map(|t_| upper(t(t_.name), chinese)).collect(),
        tab,
        lines,
        picked,
        help_title: upper(&help_title, chinese),
        help_text,
        badge,
        options,
        choosing: s.menu.look.choosing,
        notes,
        foot_note,
        pad: s.menu.look.pad,
        ask_reset: s.menu.look.ask_reset,
        ask_close: s.menu.look.ask_close,
        staged_count,
        see: menu::see(s),
        text: text_size(s).2,
        words: Words {
            options: t("look.options").to_owned(),
            buttons: [
                ("RESET PAGE".to_owned(), 'Y'),
                ("DEFAULT".to_owned(), 'X'),
                ("PAGE".to_owned(), 'T'),
                ("SELECT".to_owned(), 'A'),
                ("CLOSE".to_owned(), 'B'),
            ],
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t("look.reset.text").to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
        },
    }
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

/// The value an option has in the file (the environment's first), if any.
fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

/// The output size chosen (at the next start), else the console's default.
fn output_size(s: &State) -> (u32, u32) {
    match opt_of(s, "resolution").and_then(value_of) {
        Some(v) => larp_game::settings::size_of(v),
        None if crate::console::current() == crate::console::Console::SeriesS => (1920, 1080),
        None => (3840, 2160),
    }
}

/// Whether DLSS or FSR upscales (the default is the layer's DLSS or FSR).
fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

/// Whether the option does nothing as the others stand (auto-dimmed in the list).
fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" | "taa" => upscaler_on(s),
        "upscaler_mode" | "upscaler_sharpening" => !upscaler_on(s),
        "frame_generator" => opt_of(s, "frame_generation").and_then(value_of).unwrap_or(0.0) == 0.0,
        "motion_blur_limit" | "motion_blur_scale" => {
            opt_of(s, "motion_blur").and_then(value_of) == Some(0.0)
        }
        "sync_interval" => opt_of(s, "frame_rate").and_then(value_of).is_some_and(|v| v > 0.0),
        _ => false,
    }
}

/// The render size of a value of the render scale or of the upscaler's mode,
/// after its name: "2/3 · 1280 × 720".
fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title.map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let r = match &opt.env {
                Some((_, v)) => *v,
                None => pick.map_or(0.5, |i| opt.def.choices[i].value),
            };
            let side = |x: u32| (((x as f64 * r) / 16.0).round() as u32 * 16).max(16);
            Some((side(w), side(h)))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · {a} × {b}"),
        None => text,
    }
}

/// Shows the menu as it stands in the new look, from the next present on.
/// False if it cannot be (the caller shows the classic panel).
pub(super) fn show(s: &State) -> bool {
    if s.opts.is_empty() {
        return false;
    }
    static GDI_OK: OnceLock<bool> = OnceLock::new();
    if matches!(GDI_OK.get(), Some(false)) {
        return false;
    }
    let v = view(s);
    // Probe GDI capability once rather than rasterizing 320x180 on every key press.
    if !*GDI_OK.get_or_init(|| paint(&v, 320, 180).is_some()) {
        return false;
    }
    larp_gpu::overlay::show_painted(Arc::new(move |w, h| paint(&v, w, h)));
    true
}

// ---------------------------------------------------------------- painting

type Rgb = (u8, u8, u8);

const BG_TOP: Rgb = (0x0D, 0x11, 0x1B);
const BG_BOT: Rgb = (0x13, 0x18, 0x26);
const CARD_BG: Rgb = (0x17, 0x1D, 0x2E);
const ROW_HOVER: Rgb = (0x1D, 0x28, 0x40);
const PILL_IDLE: Rgb = (0x15, 0x1B, 0x2A);
const PILL_ACTIVE: Rgb = (0x1E, 0x2D, 0x47);
const BORDER: Rgb = (0x2A, 0x36, 0x54);
const CYAN: Rgb = (0x22, 0xD3, 0xEE);
const SKY: Rgb = (0x38, 0xBD, 0xF8);
const PINK: Rgb = (0xF4, 0x72, 0xB6);
const EMERALD: Rgb = (0x34, 0xD3, 0x99);
const AMBER: Rgb = (0xFB, 0xBF, 0x24);
const WHITE: Rgb = (0xF8, 0xFA, 0xFC);
const IVORY: Rgb = (0xFF, 0xFF, 0xFF);
const MUTED: Rgb = (0x94, 0xA3, 0xB8);
const DIM: Rgb = (0x64, 0x74, 0x8B);

const TITLE_FACE: &str = "Bahnschrift SemiBold Condensed";
const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Verdana";
const CHINESE_FACE: &str = "Microsoft YaHei UI";

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;

type Font = (&'static str, u32, i32);

/// A DIB section to paint on: shapes into its pixels, text with GDI as it
/// comes (GDI leaves the alpha byte of the pixels it touched at 0, which
/// [`Canvas::finish`] makes solid).
struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    w: i32,
    h: i32,
    fonts: HashMap<Font, *mut c_void>,
    chinese: bool,
}

impl Canvas {
    fn new(w: u32, h: u32, chinese: bool) -> Option<Canvas> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        // SAFETY: a DC and a DIB section of our own, released in `drop`.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas { dc, bitmap, old, bits: bits.cast(), w: w as i32, h: h as i32, fonts: HashMap::new(), chinese })
        }
    }

    fn px(&mut self) -> &mut [u8] {
        // SAFETY: the DIB section's pixels, 4 bytes each, ours while the canvas lives; GDI's
        // drawing so far is finished first.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font(&mut self, (face, px, weight): Font) -> *mut c_void {
        let face = if self.chinese { CHINESE_FACE } else { face };
        *self.fonts.entry((face, px, weight)).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            // SAFETY: a font of our own, deleted in `drop`.
            unsafe { CreateFontW(-(px as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, ANTIALIASED_QUALITY, 0, name.as_ptr()) }
        })
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = GdiSize { cx: 0, cy: 0 };
        // SAFETY: our DC and font; the text and size are ours.
        unsafe {
            SelectObject(self.dc, f);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    /// Text at `x` with its middle at `mid`.
    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let top = mid - font.1 as f32 * if font.0 == BODY_FACE { 0.70 } else { 0.62 };
        // SAFETY: our DC and font; the text is ours.
        unsafe {
            SelectObject(self.dc, f);
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    /// `text` cut with "…" to fit `room`.
    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    /// `text` broken into lines no wider than `room`.
    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let cjk = text.chars().any(|c| larp_core::i18n::char_width(c) > 1);
        let pieces: Vec<String> =
            if cjk { text.chars().map(String::from).collect() } else { text.split_whitespace().map(|w| format!("{w} ")).collect() };
        for p in pieces {
            let next = format!("{line}{p}");
            if !line.is_empty() && self.width(next.trim_end(), font) > room {
                lines.push(line.trim_end().to_owned());
                line = p;
            } else {
                line = next;
            }
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    /// `rgb` over pixel `(x, y)` by `a`; `solid`: the pixel becomes as solid as that much of it.
    fn put(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, (r, g, b): Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= w || y >= h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * w + x) as usize * 4;
        let p = &mut px[i..i + 4];
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, solid);
            }
        }
    }

    fn gradient(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, left: Rgb, right: Rgb) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            let c = mix_rgb(left, right, t);
            for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, c, cx * cy, true);
            }
        }
    }

    fn outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, rgb: Rgb, a: f32) {
        self.rect(x0, y0, x1, y0 + t, rgb, a, true);
        self.rect(x0, y1 - t, x1, y1, rgb, a, true);
        self.rect(x0, y0 + t, x0 + t, y1 - t, rgb, a, true);
        self.rect(x1 - t, y0 + t, x1, y1 - t, rgb, a, true);
    }

    /// A shape by its signed distance (negative inside) over its box, smoothed at the edge.
    fn shape(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), rgb: Rgb, a: f32, solid: bool, d: impl Fn(f32, f32) -> f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    Self::put(px, w, h, x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    fn capsule(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb) {
        let r = h / 2.0;
        let (ax, bx, cy) = (x + r, x + w - r, y + r);
        self.shape((x, y, x + w, y + h), rgb, 1.0, true, |px, py| {
            let qx = px.clamp(ax, bx);
            ((px - qx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, 1.0, true, |px, py| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, t: f32, rgb: Rgb) {
        self.shape((cx - r - t, cy - r - t, cx + r + t, cy + r + t), rgb, 1.0, true, |px, py| {
            (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - t / 2.0
        });
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, true, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    /// A chevron pointing left or right, its middle at `(x, y)`, `h` high.
    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.45 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.13).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb);
    }

    /// Converts the DIB to RGBA: pixels inside `regions` turn GDI's alpha-0
    /// text pixels opaque (255), while pixels outside stay 100% transparent (0)
    /// so live gameplay shows untouched beside the floating drawer.
    fn finish_regions(mut self, regions: &[(i32, i32, i32, i32)]) -> Vec<[u8; 4]> {
        let w = self.w as usize;
        let h = self.h as usize;
        let px = self.px();
        let mut out = vec![[0u8; 4]; w * h];
        for y in 0..h {
            let yi = y as i32;
            for x in 0..w {
                let xi = x as i32;
                if regions.iter().any(|&(x0, y0, x1, y1)| xi >= x0 && xi < x1 && yi >= y0 && yi < y1) {
                    let i = (y * w + x) * 4;
                    let a = px[i + 3];
                    out[y * w + x] = [px[i + 2], px[i + 1], px[i], if a == 0 { 255 } else { a }];
                }
            }
        }
        out
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects created by `new` and `font`, deselected before deletion.
        unsafe {
            SelectObject(self.dc, self.old);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

/// The reference's measures scaled into the picture: `k` reference pixels to one, and the
/// 16:9 area's corner.
#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    /// The text's own scale ([`TEXTS`]).
    text: f32,
}

impl Geo {
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn px(&self, v: f32) -> u32 {
        (v * self.k * self.text).round().max(8.0) as u32
    }
}

/// A row's control at the right of the list, its middle at `mid`.
#[allow(clippy::too_many_arguments)]
fn draw_control(
    c: &mut Canvas,
    geo: Geo,
    control: Control,
    value: &str,
    values: &[String],
    mid: f32,
    arrow_right: f32,
    picked: bool,
    dim: bool,
    font: Font,
    label_end: f32,
    yes_no: (&str, &str),
) {
    let val_ink = if dim { DIM } else if picked { WHITE } else { MUTED };
    let arrow_ink = if dim { DIM } else if picked { CYAN } else { DIM };
    let chevron_h = geo.s(14.0);
    match control {
        Control::Switch(on) => {
            let (x, wd, ht) = (geo.x(arrow_right - 52.0), geo.s(54.0), geo.s(26.0));
            let track = if on { CYAN } else if picked { (0x33, 0x41, 0x55) } else { (0x24, 0x2E, 0x42) };
            c.capsule(x, mid - ht / 2.0, wd, ht, track);
            let r = ht / 2.0 - geo.s(3.0);
            let cx = if on { x + wd - ht / 2.0 } else { x + ht / 2.0 };
            c.disc(cx, mid, r, IVORY);
            c.text_right(x - geo.s(14.0), mid, if on { yes_no.0 } else { yes_no.1 }, font, if on { CYAN } else { val_ink });
        }
        Control::Choice => {
            let right_x = geo.x(arrow_right);
            let left_x = geo.x(arrow_right - 28.0);
            let end = if values.len() > 1 { geo.x(arrow_right - 46.0) } else { right_x };
            let room = (end - label_end - geo.s(22.0)).max(geo.s(150.0));
            let shown = c.fitted(value, font, room);
            c.text_right(end, mid, &shown, font, val_ink);
            if values.len() > 1 {
                c.chevron(left_x, mid, chevron_h, false, arrow_ink);
                c.chevron(right_x, mid, chevron_h, true, arrow_ink);
            }
        }
    }
}

/// A compact button prompt ending at `right`; returns where it begins.
#[allow(clippy::too_many_arguments)]
fn foot_button(c: &mut Canvas, geo: Geo, right: f32, mid: f32, word: &str, key: char, pad: bool, px: u32) -> f32 {
    let r = geo.s(13.0) * geo.text.min(1.2);
    let gap = geo.s(8.0);
    let key_font = (HEAD_FACE, geo.px(16.0), 700);
    let boxed = |c: &mut Canvas, k: &str| {
        let kw = c.width(k, key_font);
        let key_w = kw + geo.s(14.0);
        c.rect(right - key_w, mid - r, right, mid + r, PILL_ACTIVE, 0.95, true);
        c.outline(right - key_w, mid - r, right, mid + r, geo.s(1.3).max(1.0), BORDER, 1.0);
        c.text(right - key_w + geo.s(7.0), mid, k, key_font, CYAN);
        key_w
    };
    let key_w = if key == 'T' {
        boxed(c, if pad { "LB/RB" } else { "Q/E" })
    } else if pad {
        let cx = right - r;
        c.ring(cx, mid, r - geo.s(1.0), geo.s(1.8), CYAN);
        let k = key.to_string();
        let kf = (HEAD_FACE, geo.px(17.0), 700);
        let kw = c.width(&k, kf);
        c.text(cx - kw / 2.0, mid, &k, kf, WHITE);
        2.0 * r
    } else {
        boxed(
            c,
            match key {
                'A' => "ENTER",
                'X' => "SPACE",
                'Y' => "F",
                _ => "ESC",
            },
        )
    };
    let font = (HEAD_FACE, px, 400);
    let ww = c.width(word, font);
    let x = right - key_w - gap - ww;
    c.text(x, mid, word, font, MUTED);
    x
}

/// Paints the unified dark-glass floating F10 overlay for output `w` x `h`.
fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if w < 64 || h < 36 {
        return None;
    }
    let mut c = Canvas::new(w, h, v.chinese)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: 0.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };

    // Floating left-side dark-glass panel (right half stays 100% transparent live game).
    let (px0, py0, px1, py1): (f32, f32, f32, f32) = (26.0, 24.0, 962.0, 1056.0);
    let (rx0, ry0, rx1, ry1) = (
        (geo.x(px0).floor() as i32).clamp(0, w as i32),
        (geo.y(py0).floor() as i32).clamp(0, h as i32),
        (geo.x(px1).ceil() as i32).clamp(0, w as i32),
        (geo.y(py1).ceil() as i32).clamp(0, h as i32),
    );
    let mut regions = vec![(rx0, ry0, rx1, ry1)];

    // Paint panel vertical dark-glass gradient with user opacity (`see`).
    {
        let alpha = (255.0 * (1.0 - f32::from(v.see.min(80)) / 100.0)).round().clamp(32.0, 255.0) as u8;
        let span_y = (ry1 - ry0).max(1) as f32;
        let px = c.px();
        for y in ry0..ry1 {
            let t = (y - ry0) as f32 / span_y;
            let col = mix_rgb(BG_TOP, BG_BOT, t);
            for x in rx0..rx1 {
                let i = (y as usize * w as usize + x as usize) * 4;
                px[i..i + 4].copy_from_slice(&[col.2, col.1, col.0, alpha]);
            }
        }
    }

    let line_t = geo.s(1.5).max(1.0);
    // Subtle dark-glass border + top Vice cyan-to-pink accent stripe.
    c.outline(geo.x(px0), geo.y(py0), geo.x(px1), geo.y(py1), line_t, BORDER, 1.0);
    c.gradient(geo.x(px0), geo.y(py0), geo.x(px1), geo.y(py0 + 4.0), CYAN, PINK);

    let title_font = (TITLE_FACE, geo.px(32.0), 700);
    let tab_font = (HEAD_FACE, geo.px(21.0), 700);
    let heading_font = (HEAD_FACE, geo.px(20.0), 700);
    let label_font = (BODY_FACE, geo.px(20.0), 400);
    let help_title_font = (HEAD_FACE, geo.px(24.0), 700);
    let help_font = (BODY_FACE, geo.px(18.5), 400);
    let help_strong = (BODY_FACE, geo.px(18.5), 600);
    let badge_font = (HEAD_FACE, geo.px(15.5), 700);

    // Header row
    c.text(geo.x(50.0), geo.y(62.0), &v.title, title_font, WHITE);

    // 4 clean category pills (no scrolling 10-tab clutter)
    let (ty0, ty1) = (geo.y(92.0), geo.y(134.0));
    let tmid = (ty0 + ty1) / 2.0;
    let (key_l, key_r) = if v.pad { ("LB", "RB") } else { ("Q", "E") };
    let kf = (HEAD_FACE, geo.px(16.0), 700);
    for (kname, kx0, kx1) in [(key_l, 48.0, 90.0), (key_r, 898.0, 940.0)] {
        c.rect(geo.x(kx0), ty0 + geo.s(6.0), geo.x(kx1), ty1 - geo.s(6.0), PILL_IDLE, 0.95, true);
        c.outline(geo.x(kx0), ty0 + geo.s(6.0), geo.x(kx1), ty1 - geo.s(6.0), line_t, BORDER, 1.0);
        let kw = c.width(kname, kf);
        c.text((geo.x(kx0) + geo.x(kx1) - kw) / 2.0, tmid, kname, kf, CYAN);
    }
    let tab_count = v.tabs.len().max(1);
    let strip_x0 = 98.0;
    let strip_x1 = 890.0;
    let gap = 8.0;
    let pill_w = ((strip_x1 - strip_x0) - gap * (tab_count.saturating_sub(1) as f32)) / (tab_count as f32);
    for (i, name) in v.tabs.iter().enumerate() {
        let x0 = strip_x0 + i as f32 * (pill_w + gap);
        let x1 = x0 + pill_w;
        let active = i == v.tab;
        c.rect(geo.x(x0), ty0, geo.x(x1), ty1, if active { PILL_ACTIVE } else { PILL_IDLE }, if active { 0.96 } else { 0.72 }, true);
        if active {
            c.rect(geo.x(x0), ty1 - geo.s(3.0), geo.x(x1), ty1, CYAN, 1.0, true);
        } else {
            c.outline(geo.x(x0), ty0, geo.x(x1), ty1, geo.s(1.0), BORDER, 0.7);
        }
        let fitted = c.fitted(name, tab_font, geo.s(pill_w - 14.0));
        let tw = c.width(&fitted, tab_font);
        c.text(geo.x(x0) + (geo.s(pill_w) - tw) / 2.0, tmid, &fitted, tab_font, if active { WHITE } else { MUTED });
    }
    c.rect(geo.x(46.0), geo.y(144.0), geo.x(940.0), geo.y(144.0) + line_t, BORDER, 0.85, true);

    // Scrolling option list
    let (top, bottom): (f32, f32) = (154.0, 774.0);
    let row_h = 54.0;
    let head_h = 36.0;
    let mut ys: Vec<(f32, f32)> = Vec::with_capacity(v.lines.len());
    let mut y = top;
    for (i, l) in v.lines.iter().enumerate() {
        if matches!(l, Line::Heading(_)) {
            if i > 0 {
                y += 14.0;
            }
            ys.push((y, y + head_h));
            y += head_h;
        } else {
            ys.push((y, y + row_h));
            y += row_h;
        }
    }
    let content_end = y;
    let mut scroll: f32 = 0.0;
    if let Some(&(_, end)) = ys.get(v.picked) {
        let at = v.picked;
        let first = if at > 0 && matches!(v.lines[at - 1], Line::Heading(_)) { at - 1 } else { at };
        if end > bottom {
            scroll = end - bottom;
        }
        if ys[first].0 - scroll < top {
            scroll = ys[first].0 - top;
        }
    }
    scroll = scroll.clamp(0.0, (content_end - bottom).max(0.0));

    let (lx0, lx1): (f32, f32) = (46.0, 932.0);
    let arrow_right = 910.0;
    let yes_no = (t("menu.choice.on"), t("menu.choice.off"));
    let mut counter = (0usize, 0usize);
    let mut picked_mid_ref = 320.0f32;
    for (i, (l, &(y0, y1))) in v.lines.iter().zip(&ys).enumerate() {
        if matches!(l, Line::Row { .. }) {
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid_ref = (y0 + y1) / 2.0;
        let mid = geo.y(mid_ref);
        match l {
            Line::Heading(title) => {
                let hmid = geo.y(y0 + 21.0);
                // Crisp accent pip + section title + subtle trailing divider rule.
                c.rect(geo.x(lx0 + 4.0), hmid - geo.s(7.0), geo.x(lx0 + 7.5), hmid + geo.s(7.0), CYAN, 0.9, true);
                let tx = geo.x(lx0 + 16.0);
                c.text(tx, hmid, title, heading_font, SKY);
                let rule_x0 = tx + c.width(title, heading_font) + geo.s(14.0);
                let rule_x1 = geo.x(lx1 - 6.0);
                if rule_x0 + geo.s(20.0) < rule_x1 {
                    c.rect(rule_x0, hmid, rule_x1, hmid + geo.s(1.2).max(1.0), BORDER, 0.75, false);
                }
            }
            Line::Row { label, value, values, control, dim, pending, staged } => {
                let picked = i == v.picked;
                if picked {
                    picked_mid_ref = mid_ref;
                    c.rect(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx1), geo.y(y1 - 2.0), ROW_HOVER, 0.95, true);
                    c.rect(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx0 + 4.0), geo.y(y1 - 2.0), CYAN, 1.0, true);
                } else {
                    c.rect(geo.x(lx0 + 8.0), geo.y(y1) - geo.s(1.0), geo.x(lx1 - 6.0), geo.y(y1), BORDER, 0.45, false);
                }
                if *staged {
                    c.disc(geo.x(lx0 + 13.0), mid, geo.s(3.5), CYAN);
                } else if *pending {
                    c.disc(geo.x(lx0 + 13.0), mid, geo.s(3.5), AMBER);
                }
                let ink = if *dim { DIM } else if picked { WHITE } else { IVORY };
                let label_x = geo.x(lx0 + 22.0);
                let label = c.fitted(label, label_font, geo.s(415.0));
                c.text(label_x, mid, &label, label_font, ink);
                let label_end = label_x + c.width(&label, label_font);
                draw_control(&mut c, geo, *control, value, values, mid, arrow_right, picked, *dim, label_font, label_end, yes_no);
            }
        }
    }

    // Header right-side counter ("3 / 18")
    if counter.0 > 0 {
        let cf = (HEAD_FACE, geo.px(20.0), 400);
        let count_text = format!("{} / {}", counter.0, counter.1);
        c.text_right(geo.x(938.0), geo.y(62.0), &count_text, cf, MUTED);
    }

    // Scrollbar
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        let (bx0, bx1) = (geo.x(940.0), geo.x(946.0));
        c.rect(bx0, geo.y(top), bx1, geo.y(bottom), PILL_IDLE, 0.6, true);
        let shown = (bottom - top) / total;
        let t0 = top + (bottom - top) * (scroll / total);
        let t1 = (t0 + (bottom - top) * shown).min(bottom);
        c.rect(bx0, geo.y(t0), bx1, geo.y(t1), CYAN, 0.75, true);
    }

    // Bottom Gamer Info Card inside panel
    let (ix0, iy0, ix1, iy1): (f32, f32, f32, f32) = (46.0, 788.0, 940.0, 988.0);
    c.rect(geo.x(ix0), geo.y(iy0), geo.x(ix1), geo.y(iy1), CARD_BG, 0.94, true);
    c.outline(geo.x(ix0), geo.y(iy0), geo.x(ix1), geo.y(iy1), line_t, BORDER, 1.0);
    let badge_info = match v.badge {
        Badge::Live => Some(("LIVE", EMERALD)),
        Badge::OnClose => Some(("APPLY ON CLOSE", SKY)),
        Badge::Restart => Some(("NEXT START", AMBER)),
        Badge::Locked => Some(("ENV LOCKED", MUTED)),
        Badge::None => None,
    };
    let mut title_room = geo.s(ix1 - ix0 - 32.0);
    if let Some((btext, bcol)) = badge_info {
        let bw = c.width(btext, badge_font) + geo.s(18.0);
        let bh = geo.s(24.0);
        let bx1 = geo.x(ix1 - 16.0);
        let bx0 = bx1 - bw;
        let bmid = geo.y(iy0 + 26.0);
        c.rect(bx0, bmid - bh / 2.0, bx1, bmid + bh / 2.0, bcol, 0.18, true);
        c.outline(bx0, bmid - bh / 2.0, bx1, bmid + bh / 2.0, geo.s(1.2).max(1.0), bcol, 0.9);
        c.text(bx0 + geo.s(9.0), bmid, btext, badge_font, bcol);
        title_room -= bw + geo.s(14.0);
    }
    let fitted_title = c.fitted(&v.help_title, help_title_font, title_room);
    c.text(geo.x(ix0 + 16.0), geo.y(iy0 + 26.0), &fitted_title, help_title_font, WHITE);

    let mut hy = iy0 + 58.0;
    let step = 28.0;
    let text_room = geo.s(ix1 - ix0 - 32.0);
    for l in c.wrap(&v.help_text, help_font, text_room).into_iter().take(3) {
        c.text(geo.x(ix0 + 16.0), geo.y(hy), &l, help_font, MUTED);
        hy += step;
    }
    for note in &v.notes {
        let (warn, plain) = note.split_once('\t').unwrap_or((note.as_str(), ""));
        for (part, ink) in [(warn, PINK), (plain, SKY)] {
            for l in c.wrap(part, help_font, text_room) {
                if hy > iy1 - 14.0 {
                    break;
                }
                c.text(geo.x(ix0 + 16.0), geo.y(hy), &l, help_font, ink);
                hy += step;
            }
        }
    }

    // Footer bar inside panel
    let foot_mid = geo.y(1022.0);
    let foot_px = geo.px(18.0);
    let mut right = geo.x(940.0);
    // Show compact button set that always fits cleanly inside the drawer
    for (word, key) in v.words.buttons.iter().rev() {
        if *key == 'T' {
            continue; // Already shown beside the 4 pills
        }
        right = foot_button(&mut c, geo, right, foot_mid, word, *key, v.pad, foot_px);
        right -= geo.s(18.0);
    }
    if let Some(note) = &v.foot_note {
        let f = (BODY_FACE, geo.px(17.0), 600);
        let avail = (right - geo.x(50.0)).max(geo.s(120.0));
        let note = c.fitted(note, f, avail);
        c.text(geo.x(50.0), foot_mid, &note, f, CYAN);
    }

    // Optional floating picker popover docked cleanly beside the left panel
    if let Some(chosen) = v.choosing
        && v.options.len() > 1
    {
        let max_show = 14usize;
        let shown_count = v.options.len().min(max_show);
        let pop_item_h = 40.0f32;
        let pop_h = 54.0 + shown_count as f32 * pop_item_h + 14.0;
        let pop_x0 = 978.0f32;
        let pop_x1 = 1456.0f32;
        let pop_y0 = (picked_mid_ref - pop_h / 2.0).clamp(92.0, (1048.0 - pop_h).max(92.0));
        let pop_y1 = pop_y0 + pop_h;
        let (qx0, qy0, qx1, qy1) = (
            (geo.x(pop_x0).floor() as i32).clamp(0, w as i32),
            (geo.y(pop_y0).floor() as i32).clamp(0, h as i32),
            (geo.x(pop_x1).ceil() as i32).clamp(0, w as i32),
            (geo.y(pop_y1).ceil() as i32).clamp(0, h as i32),
        );
        regions.push((qx0, qy0, qx1, qy1));
        {
            let px = c.px();
            for y in qy0..qy1 {
                for x in qx0..qx1 {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    px[i..i + 4].copy_from_slice(&[CARD_BG.2, CARD_BG.1, CARD_BG.0, 242]);
                }
            }
        }
        c.outline(geo.x(pop_x0), geo.y(pop_y0), geo.x(pop_x1), geo.y(pop_y1), line_t, CYAN, 0.85);
        c.text(geo.x(pop_x0 + 18.0), geo.y(pop_y0 + 28.0), &v.words.options, help_title_font, CYAN);
        c.rect(geo.x(pop_x0 + 14.0), geo.y(pop_y0 + 46.0), geo.x(pop_x1 - 14.0), geo.y(pop_y0 + 46.0) + line_t, BORDER, 0.9, true);

        let start = chosen.saturating_sub(max_show / 2).min(v.options.len().saturating_sub(shown_count));
        for (slot, (idx, (text, is_current))) in v.options.iter().enumerate().skip(start).take(shown_count).enumerate() {
            let oy0 = pop_y0 + 54.0 + slot as f32 * pop_item_h;
            let omid = geo.y(oy0 + pop_item_h / 2.0);
            let focused = idx == chosen;
            if focused {
                c.rect(geo.x(pop_x0 + 8.0), geo.y(oy0 + 2.0), geo.x(pop_x1 - 8.0), geo.y(oy0 + pop_item_h - 2.0), ROW_HOVER, 0.98, true);
                c.rect(geo.x(pop_x0 + 8.0), geo.y(oy0 + 2.0), geo.x(pop_x0 + 12.0), geo.y(oy0 + pop_item_h - 2.0), CYAN, 1.0, true);
            }
            if *is_current {
                c.disc(geo.x(pop_x0 + 24.0), omid, geo.s(4.0), PINK);
            }
            let fitted = c.fitted(text, if *is_current { help_strong } else { help_font }, geo.s(pop_x1 - pop_x0 - 52.0));
            c.text(geo.x(pop_x0 + 38.0), omid, &fitted, if *is_current { help_strong } else { help_font }, if focused { WHITE } else if *is_current { IVORY } else { MUTED });
        }
    }

    // In-panel apply/discard confirmation modal on Esc/B with staged changes
    if v.ask_close {
        c.rect(geo.x(px0), geo.y(py0), geo.x(px1), geo.y(py1), BG_TOP, 0.96, true);
        c.outline(geo.x(px0), geo.y(py0), geo.x(px1), geo.y(py1), line_t, CYAN, 0.9);
        let big = (HEAD_FACE, geo.px(48.0), 700);
        let mut yy = 385.0;
        c.text(geo.x(80.0), geo.y(yy), "UNSAVED CHANGES", big, WHITE);
        yy += 56.0;
        c.gradient(geo.x(80.0), geo.y(yy + 8.0), geo.x(860.0), geo.y(yy + 11.0), CYAN, PINK);
        let msg = if v.staged_count == 1 {
            "1 setting change is staged. Apply it now in one batch, discard it to keep what is running, or stay in the menu.".to_owned()
        } else {
            format!(
                "{} setting changes are staged. Apply them together in one batch, discard them to keep what is running, or stay in the menu.",
                v.staged_count
            )
        };
        let mut ty = yy + 46.0;
        for l in c.wrap(&msg, label_font, geo.s(780.0)) {
            c.text(geo.x(80.0), geo.y(ty), &l, label_font, MUTED);
            ty += 34.0;
        }
        let mut r = geo.x(920.0);
        r = foot_button(&mut c, geo, r, foot_mid, "DISCARD", 'B', v.pad, foot_px);
        r -= geo.s(24.0);
        r = foot_button(&mut c, geo, r, foot_mid, "STAY", 'X', v.pad, foot_px);
        r -= geo.s(24.0);
        foot_button(&mut c, geo, r, foot_mid, "APPLY & CLOSE", 'A', v.pad, foot_px);
    }

    // In-panel reset confirmation modal (keeps right half of gameplay clear)
    if v.ask_reset {
        c.rect(geo.x(px0), geo.y(py0), geo.x(px1), geo.y(py1), BG_TOP, 0.96, true);
        c.outline(geo.x(px0), geo.y(py0), geo.x(px1), geo.y(py1), line_t, PINK, 0.9);
        let big = (HEAD_FACE, geo.px(48.0), 700);
        let mut yy = 400.0;
        for l in c.wrap(&v.words.reset_title, big, geo.s(820.0)) {
            c.text(geo.x(80.0), geo.y(yy), &l, big, WHITE);
            yy += 56.0;
        }
        c.gradient(geo.x(80.0), geo.y(yy + 8.0), geo.x(860.0), geo.y(yy + 11.0), CYAN, PINK);
        let mut ty = yy + 46.0;
        for l in c.wrap(&v.words.reset_text, label_font, geo.s(780.0)) {
            c.text(geo.x(80.0), geo.y(ty), &l, label_font, MUTED);
            ty += 34.0;
        }
        let mut r = geo.x(920.0);
        r = foot_button(&mut c, geo, r, foot_mid, &v.words.no, 'B', v.pad, foot_px);
        r -= geo.s(26.0);
        foot_button(&mut c, geo, r, foot_mid, &v.words.yes, 'A', v.pad, foot_px);
    }

    Some((w, h, c.finish_regions(&regions)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_sections_group_untested_options() {
        assert_eq!(graphics_section("shadow_soft_shadows"), 1);
        assert_eq!(graphics_section("rt_local_shadows"), 1);
        assert_eq!(graphics_section("water_quality"), 2);
        assert_eq!(graphics_section("tree_quality"), 3);
        assert_eq!(graphics_section("texture_distance_hd_models"), 4);
        assert_eq!(graphics_section("tex_lod_scale_hd"), 4);
        assert_eq!(graphics_section("async_compute_enabled"), 4);
        assert_eq!(graphics_section("lighting_quality"), 0);
        assert!(hidden_untested("desired_fps"));
        assert!(hidden_untested("texture_quality"));
        assert!(!hidden_untested("water_quality"));
    }

    #[test]
    fn vendor_filter_hides_irrelevant_gpu_rows() {
        const AMD: u32 = 0x1002;
        const NVIDIA: u32 = 0x10de;
        // On AMD: hide NVIDIA-only controls, keep AMD Anti-Lag 2.
        assert!(hidden_for_vendor("reflex", Some(AMD)));
        assert!(hidden_for_vendor("+mfg_unlocker", Some(AMD)));
        assert!(hidden_for_vendor("+fg_backend", Some(AMD)));
        assert!(hidden_for_vendor("*heap", Some(AMD)));
        assert!(hidden_for_vendor("nvapi_cvv", Some(AMD)));
        assert!(!hidden_for_vendor("antilag2", Some(AMD)));
        // On NVIDIA: hide AMD Anti-Lag 2, keep NVIDIA controls.
        assert!(hidden_for_vendor("antilag2", Some(NVIDIA)));
        assert!(!hidden_for_vendor("reflex", Some(NVIDIA)));
        assert!(!hidden_for_vendor("*heap", Some(NVIDIA)));
        // Before device init: hide nothing.
        assert!(!hidden_for_vendor("reflex", None));
        assert!(!hidden_for_vendor("antilag2", None));
    }

    #[test]
    fn layout_has_dedicated_system_tab_and_clean_controls() {
        let names: Vec<&str> = LAYOUT.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["Performance", "Display", "Controls", "System"]);
        let controls = LAYOUT.iter().find(|(tab, _)| *tab == "Controls").unwrap();
        assert!(!controls.1.iter().any(|(_, items)| items.contains(&"*quit") || items.contains(&"*see")));
        let system = LAYOUT.iter().find(|(tab, _)| *tab == "System").unwrap();
        assert!(system.1.iter().any(|(_, items)| items.contains(&"*restart") && items.contains(&"*quit")));
        assert!(system.1.iter().any(|(_, items)| items.contains(&"+panel_shown") && !items.contains(&"+perf_overlay")));
    }

    #[test]
    fn every_key_of_the_layout_is_a_picture_option_or_a_row_of_its_own() {
        use larp_game::settings::{Page, SETTINGS};
        for (tab, sections) in LAYOUT {
            assert!(!tab.is_empty());
            for (section, keys) in *sections {
                assert!(!section.is_empty());
                for key in *keys {
                    if key.starts_with('*') {
                        continue;
                    }
                    if let Some(start) = key.strip_prefix('+') {
                        assert!(super::super::extra::start(start).is_some(), "{tab} {section}: {key}");
                    } else {
                        let def = SETTINGS.iter().find(|s| s.key == *key);
                        assert!(def.is_some_and(|s| s.page == Page::Picture), "{tab} {section}: {key}");
                    }
                }
            }
        }
    }

    #[test]
    fn controls_tab_includes_keyboard_driving_toggle() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "Controls")
            .expect("Controls page");
        assert!(
            controls
                .1
                .iter()
                .any(|(_, items)| items.contains(&"*keyboard_driving"))
        );
    }

    #[test]
    fn controls_tab_includes_input_mode_and_prompts() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "Controls")
            .expect("Controls page");
        assert!(controls.1.iter().any(|(_, items)| items.contains(&"+controls")));
        assert!(controls.1.iter().any(|(_, items)| items.contains(&"+prompts")));
    }

    #[test]
    fn heavy_settings_defer_until_close_while_lightweight_previews_stay_live() {
        use larp_game::settings::SETTINGS;
        let by_key = |k: &str| SETTINGS.iter().find(|s| s.key == k).expect(k);
        assert!(menu::defer_until_close(by_key("upscaler")));
        assert!(menu::defer_until_close(by_key("upscaler_mode")));
        assert!(menu::defer_until_close(by_key("directional_shadow_quality")));
        assert!(menu::defer_until_close(by_key("water_simulation_quality")));
        assert!(menu::defer_until_close(by_key("motion_blur")));
        assert!(!menu::defer_until_close(by_key("exposure")));
        assert!(!menu::defer_until_close(by_key("gamma")));
        assert!(!menu::defer_until_close(by_key("upscaler_sharpening")));
        assert!(!menu::defer_until_close(by_key("language")));
        assert!(!menu::defer_until_close(by_key("resolution")));
    }

    #[test]
    fn discard_staged_reverts_wanted_and_file_without_touching_running() {
        use larp_game::settings::SETTINGS;
        let idx = SETTINGS.iter().position(|s| s.key == "directional_shadow_quality").unwrap();
        let mut state = super::super::State {
            path: std::path::PathBuf::new(),
            file: super::super::file::File::parse(""),
            opts: SETTINGS
                .iter()
                .map(|def| super::super::Opt {
                    def,
                    wanted: Some(1),
                    running: Some(1),
                    queued: None,
                    staged: false,
                    title: None,
                    env: None,
                })
                .collect(),
            menu: menu::Menu::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.open = true;
        menu::change(&mut state, idx, Some(3));
        assert!(state.opts[idx].staged);
        assert_eq!(state.opts[idx].wanted, Some(3));
        assert_eq!(state.opts[idx].running, Some(1));
        assert_eq!(state.opts[idx].queued, None);
        assert_eq!(menu::staged_count(&state), 1);

        assert_eq!(menu::discard_staged(&mut state), 1);
        assert!(!state.opts[idx].staged);
        assert_eq!(state.opts[idx].wanted, Some(1));
        assert_eq!(state.opts[idx].queued, None);
        assert_eq!(menu::staged_count(&state), 0);
    }

    /// A live option's change writes the whole file while a heavy one is staged: Discard then
    /// writes the file again, or the discarded value would be on disk and taken at the next start.
    #[test]
    fn discard_after_a_live_change_leaves_the_discarded_value_off_disk() {
        use larp_game::settings::SETTINGS;
        let dir = std::env::temp_dir().join(format!("larp-discard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.ini");
        let heavy = SETTINGS.iter().position(|s| s.key == "directional_shadow_quality").unwrap();
        let live = SETTINGS.iter().position(|s| s.key == "gamma").unwrap();
        let mut state = super::super::State {
            path: path.clone(),
            file: super::super::file::File::parse(""),
            opts: SETTINGS
                .iter()
                .map(|def| super::super::Opt {
                    def,
                    wanted: Some(1),
                    running: Some(1),
                    queued: None,
                    staged: false,
                    title: None,
                    env: None,
                })
                .collect(),
            menu: menu::Menu::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.open = true;
        menu::change(&mut state, heavy, Some(3));
        assert!(state.opts[heavy].staged);
        menu::change(&mut state, live, Some(2));
        let staged_line = "directional_shadow_quality = ultra";
        assert!(std::fs::read_to_string(&path).unwrap().contains(staged_line), "the live change saved the file");
        assert_eq!(menu::discard_staged(&mut state), 1);
        let on_disk = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        super::super::QUEUED.store(false, std::sync::atomic::Ordering::Release);
        assert!(!on_disk.contains(staged_line), "the discarded value is still on disk");
        assert!(on_disk.contains("directional_shadow_quality = medium"));
    }

    fn sample(ask_reset: bool) -> View {
        let row = |label: &str, control| Line::Row {
            label: label.into(),
            value: "Quality · 1707 × 960".into(),
            values: vec!["Native".into(), "Quality · 1707 × 960".into()],
            control,
            dim: false,
            pending: true,
            staged: false,
        };
        View {
            chinese: false,
            title: "F10  SETTINGS".into(),
            tabs: vec!["PERFORMANCE".into(), "DISPLAY".into(), "GRAPHICS".into(), "CONTROLS".into(), "SYSTEM".into()],
            tab: 0,
            lines: vec![Line::Heading("UPSCALING".into()), row("Upscaler mode", Control::Choice), row("Frame gen", Control::Switch(true))],
            picked: 1,
            help_title: "UPSCALER MODE".into(),
            help_text: "Some gamer-friendly help text that wraps cleanly inside the card.".into(),
            badge: Badge::OnClose,
            options: vec![("Native".into(), false), ("Quality · 1707 × 960".into(), true)],
            choosing: None,
            notes: vec!["Output: 2560 × 1440\tActive".into()],
            foot_note: Some("1 change staged — F10 apply · Esc discard".into()),
            pad: false,
            ask_reset,
            ask_close: false,
            staged_count: 1,
            see: 20,
            text: 1.0,
            words: Words {
                options: "Options".into(),
                buttons: [('Y', "RESET PAGE"), ('X', "DEFAULT"), ('T', "PAGE"), ('A', "SELECT"), ('B', "CLOSE")].map(|(k, w)| (w.to_owned(), k)),
                reset_title: "RESET PAGE?".into(),
                reset_text: "Reset every option on this page to default.".into(),
                yes: "YES".into(),
                no: "NO".into(),
            },
        }
    }

    #[test]
    fn paints() {
        for ask in [false, true] {
            let (w, h, px) = paint(&sample(ask), 1280, 720).expect("painted");
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] == 255));
            // Right half stays transparent so live gameplay shows through.
            assert!(px.iter().any(|p| p[3] == 0));
        }
        // Panel dark-glass background is 80% opaque when see = 20.
        let (_, _, px) = paint(&sample(false), 1280, 720).unwrap();
        assert!(px.iter().any(|p| p[3] == 204));
        // Floating picker popover renders cleanly when choosing.
        let mut s = sample(false);
        s.choosing = Some(1);
        let (_, _, px_pop) = paint(&s, 1280, 720).unwrap();
        assert!(px_pop.iter().any(|p| p[3] == 242));
    }

    /// A picture of the look in `LARP_MENU_SHOT` (a .ppm file).
    #[test]
    #[ignore = "writes a picture; run with LARP_MENU_SHOT"]
    fn look_picture() {
        let Some(path) = std::env::var_os("LARP_MENU_SHOT") else { return };
        let (w, h, px) = paint(&sample(false), 1920, 1080).unwrap();
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in px {
            ppm.extend_from_slice(&p[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }
}

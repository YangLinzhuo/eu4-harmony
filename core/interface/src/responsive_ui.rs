//! Responsive UI layout adaptation for high-DPI displays and MEIOU & Taxes 3.0.
//!
//! Operates strictly in memory via Harmony's PhysFS `.gui` splice pipeline,
//! native `GuiWindow` show-time clamping, and `eu4_harmony_core_render::hd_textures`'s
//! GPU vertical background slicing — zero mod files are modified on disk.
//!
//! Implements Layer B + Layer A:
//! 1. **Continuous `if_resolution` dead-zone interpolation**: MT3 panels define
//!    `_large` (`868..1439`, ~632–950 px) and `_huge` (`>= 1440`, ~1225–1334 px)
//!    tiers, leaving 2K@1.2 (`logical_h = 1200`) and 4K@1.8 (`logical_h = 1200`)
//!    trapped in small `_large` layouts. We smoothly interpolate every paired
//!    `(max_height = 1439, min_height = 1440)` `size`/`position` block to fit
//!    the exact live logical screen height `logical_h - bottom_margin` and crop
//!    the `_huge` panel background on the GPU preserving ornate top/bottom art.
//! 2. **Trade view number truncation fix**: widens cramped `total_power` (40px),
//!    `current_power` (40px), `current_value` (55px), and stat/ship-power boxes
//!    in `countrytradeview.gui` and `tradeinterface.gui`, aligning sort headers.
//! 3. **Outliner & MT3 Atlas safety**: expands `outliner_configuration` height
//!    on tall screens and prevents `mtui_atlas_window` from sliding under the
//!    topbar at high `gui_scale`.
//! 4. **Engine-level viewport anti-overflow clamping (Layer A)**: catalogs
//!    top-level non-fullscreen, non-animated windows/dialogs as `.gui` files
//!    load and clamps any off-screen or topbar-occluded popup into the live
//!    logical viewport when shown.
//! 5. **Smart `gui_scale` advisor (Layer A)**: evaluates physical resolution,
//!    live logical viewport, and layout tier, logging recommended `gui_scale`
//!    targets when a display is cramped (`< 868`) or microscopic (`> 1600`).
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::gui::{classes, functions};
use eu4_harmony_core_native::objects::{GuiElement, GuiManager, GuiWindow, NativeString};
use eu4_harmony_core_native::physfs;
use eu4_harmony_core_native::splice::{Addition, Plan};
use eu4_harmony_core_render::hd_textures::{self, AdaptiveBgSpec};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    enabled: bool,
    expand_panels: bool,
    fix_trade_numbers: bool,
    clamp_popups: bool,
    bottom_margin: i32,
    topbar_margin: i32,
    override_logical_h: Option<i32>,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: true, expand_panels: true, fix_trade_numbers: true, clamp_popups: true, bottom_margin: 24, topbar_margin: 96, override_logical_h: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Viewport {
    logical_w: i32,
    logical_h: i32,
    scale: f32,
    source: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScaleTier {
    Cramped,
    Compact,
    Responsive,
    NativeHuge,
    Tiny,
}

impl ScaleTier {
    fn label(self) -> &'static str {
        match self {
            Self::Cramped => "cramped (<868)",
            Self::Compact => "compact (868..959)",
            Self::Responsive => "responsive (960..1439)",
            Self::NativeHuge => "native-huge (1440..1600)",
            Self::Tiny => "tiny (>1600)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScaleAssessment {
    phys_w: i32,
    phys_h: i32,
    scale: f32,
    tier: ScaleTier,
    recommended_scale: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowMeta {
    width: i32,
    height: i32,
    moveable: bool,
    centered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewportBounds {
    width: i32,
    height: i32,
    topbar_margin: i32,
    bottom_margin: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowPos {
    x: i32,
    y: i32,
}

#[derive(Clone, Copy)]
struct PanelBgRule {
    large_sprite: &'static str,
    huge_sprite: &'static str,
    huge_tex_stem: &'static str,
    orig_w: u32,
    huge_h: u32,
    bottom_keep: u32,
}

#[derive(Clone, Copy)]
struct ScalingIncRule {
    large_name: &'static str,
    huge_name: &'static str,
    /// Value EU4 C++ adds at `_huge` (`>= 1440`), or `None` to zero both
    /// scaling increments when all widgets use direct `_huge - delta` layout.
    huge_inc_y: Option<i32>,
    /// When `true`, keep both scaling increments fixed at `huge_inc_y` and
    /// apply the entire `delta` to widget `.gui` coordinates (used when a
    /// view mixes C++-scaled widgets with unscaled `if_resolution` widgets).
    keep_inc_constant: bool,
}

#[derive(Clone, Copy)]
struct DeadZonePanelSpec {
    gui_path: &'static str,
    main_window: &'static str,
    skip_subwindows: &'static [&'static str],
    keep_huge_pos_widgets: &'static [&'static str],
    keep_huge_size_widgets: &'static [&'static str],
    /// Screen Y where the primary panel background begins (`window.y + bg.y`).
    bg_screen_top: i32,
    primary_large_h: u32,
    primary_huge_h: u32,
    scaling_inc: Option<ScalingIncRule>,
    bg_rules: &'static [PanelBgRule],
}

/// Verified MT3 1080..1439 dead-zone panels and their pixel-measured `_huge`
/// background textures. All widgets and secondary backgrounds shift by the
/// exact `_huge - delta` crop amount (`delta = primary_huge_h - target_h`) so
/// every divider, button, and list matches native 1440p `_huge` alignment with
/// zero pixel drift.
const DEAD_ZONE_PANELS: &[DeadZonePanelSpec] = &[
    DeadZonePanelSpec {
        gui_path: "interface/macrobuildinterface_override.gui",
        main_window: "macro_build_interface",
        skip_subwindows: &[],
        keep_huge_pos_widgets: &["action_type_list", "bg", "label", "action_list"],
        keep_huge_size_widgets: &["action_type_list"],
        bg_screen_top: 150,
        primary_large_h: 632,
        primary_huge_h: 1225,
        scaling_inc: Some(ScalingIncRule {
            large_name: "macrobuildview_scaling_large_min_inc",
            huge_name: "macrobuildview_scaling_huge_min_inc",
            huge_inc_y: None,
            keep_inc_constant: false,
        }),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_macrobuild_view_bg_large",
            huge_sprite: "GFX_macrobuild_view_bg_huge",
            huge_tex_stem: "gfx/interface/macrobuild_view_bg_huge",
            orig_w: 446,
            huge_h: 1225,
            bottom_keep: 80,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrysubjectsview.gui",
        main_window: "countrysubjectview",
        skip_subwindows: &[],
        keep_huge_pos_widgets: &[],
        keep_huge_size_widgets: &[],
        bg_screen_top: 130,
        primary_large_h: 743,
        primary_huge_h: 1319,
        scaling_inc: Some(ScalingIncRule {
            large_name: "countrysubjectsview_scaling_large_min_inc",
            huge_name: "countrysubjectsview_scaling_huge_min_inc",
            huge_inc_y: Some(328),
            keep_inc_constant: false,
        }),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_subject_bg_large",
            huge_sprite: "GFX_country_subject_bg_huge",
            huge_tex_stem: "gfx/interface/country_subject_bg_huge",
            orig_w: 576,
            huge_h: 1319,
            bottom_keep: 190,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrydecisionsview.gui",
        main_window: "countrydecisionsview",
        skip_subwindows: &["new_policy_window"],
        keep_huge_pos_widgets: &[],
        keep_huge_size_widgets: &[],
        bg_screen_top: 130,
        primary_large_h: 940,
        primary_huge_h: 1270,
        scaling_inc: Some(ScalingIncRule {
            large_name: "countrydecisionsview_scaling_large_min_inc",
            huge_name: "countrydecisionsview_scaling_huge_min_inc",
            huge_inc_y: None,
            keep_inc_constant: false,
        }),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_decision_view_bg_large",
            huge_sprite: "GFX_country_decision_view_bg_huge",
            huge_tex_stem: "gfx/interface/country_decision_view_bg_huge",
            orig_w: 576,
            huge_h: 1270,
            bottom_keep: 80,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrydiplomacyview.gui",
        main_window: "countrydiplomacyview",
        skip_subwindows: &["vassal_select_window"],
        keep_huge_pos_widgets: &[],
        keep_huge_size_widgets: &[],
        bg_screen_top: 130,
        primary_large_h: 928,
        primary_huge_h: 1309,
        scaling_inc: Some(ScalingIncRule {
            large_name: "countrydiploview_scaling_large_min_inc",
            huge_name: "countrydiploview_scaling_huge_min_inc",
            huge_inc_y: Some(304),
            keep_inc_constant: true,
        }),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_diplomacy_view_bg_bottom_large",
            huge_sprite: "GFX_country_diplomacy_view_bg_bottom_huge",
            huge_tex_stem: "gfx/interface/country_diplomacy_view_bg_bottom_huge",
            orig_w: 582,
            huge_h: 1309,
            bottom_keep: 80,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countryreligionview.gui",
        main_window: "countryreligionview",
        skip_subwindows: &[],
        keep_huge_pos_widgets: &[],
        keep_huge_size_widgets: &[],
        bg_screen_top: 130,
        primary_large_h: 950,
        primary_huge_h: 1284,
        scaling_inc: None,
        bg_rules: &[
            PanelBgRule {
                large_sprite: "GFX_country_religion_view_bg_bottom_large",
                huge_sprite: "GFX_country_religion_view_bg_bottom_huge",
                huge_tex_stem: "gfx/interface/country_religion_view_bg_bottom_huge",
                orig_w: 576,
                huge_h: 1284,
                bottom_keep: 112,
            },
            PanelBgRule {
                large_sprite: "GFX_country_religion_view_allreligion_bg_large",
                huge_sprite: "GFX_country_religion_view_allreligion_bg_huge",
                huge_tex_stem: "gfx/interface/country_religion_view_allreligion_bg_huge",
                orig_w: 487,
                huge_h: 819,
                bottom_keep: 20,
            },
        ],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrystabilityview.gui",
        main_window: "countrystabilityview",
        skip_subwindows: &["manage_overext_window", "cv_governmentrebels_handlerebels"],
        keep_huge_pos_widgets: &[],
        keep_huge_size_widgets: &[],
        bg_screen_top: 130,
        primary_large_h: 928,
        primary_huge_h: 1294,
        scaling_inc: Some(ScalingIncRule {
            large_name: "countrystabilityview_scaling_large_min_inc",
            huge_name: "countrystabilityview_scaling_huge_min_inc",
            huge_inc_y: Some(288),
            keep_inc_constant: true,
        }),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_government_view_bg_large",
            huge_sprite: "GFX_country_government_view_bg_huge",
            huge_tex_stem: "gfx/interface/country_government_view_bg_huge",
            orig_w: 610,
            huge_h: 1294,
            bottom_keep: 180,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrymissionsview.gui",
        main_window: "countrymissionsview",
        skip_subwindows: &[],
        keep_huge_pos_widgets: &["countrymissionsview_country_list"],
        keep_huge_size_widgets: &[],
        bg_screen_top: 130,
        primary_large_h: 932,
        primary_huge_h: 1334,
        scaling_inc: Some(ScalingIncRule {
            large_name: "countrymissionsview_scaling_large_min_inc",
            huge_name: "countrymissionsview_scaling_huge_min_inc",
            huge_inc_y: Some(335),
            keep_inc_constant: true,
        }),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_mission_view_bg_large",
            huge_sprite: "GFX_country_mission_view_bg_huge",
            huge_tex_stem: "gfx/interface/country_mission_view_bg_huge",
            orig_w: 1111,
            huge_h: 1334,
            bottom_keep: 76,
        }],
    },
];

/// Bounded capacity for the `.gui` window catalog and logged-clamp set so
/// framework memory remains strictly bounded across mods and reloads.
const MAX_CATALOG_WINDOWS: usize = 2048;
const MAX_LOGGED_CLAMPS: usize = 64;

/// Fixed HUD / edge-anchored / frontend root windows that must never be moved
/// by generic popup viewport clamping.
const HUD_BLOCKLIST: &[&str] = &[
    "alerts_parent",
    "chat_window",
    "combat",
    "country_selection_panel",
    "countryview",
    "frontend",
    "hotkey_assign_parent",
    "ledger",
    "macro_build_interface",
    "mainmenu",
    "mapmodes",
    "menubar",
    "message_icons",
    "minimap_panel",
    "multi_unitpanel",
    "outliner",
    "pause_window",
    "provinceview",
    "siege",
    "single_unitpanel",
    "speed_controls",
    "status_message_window",
    "timeline_controls",
    "topbar",
];

/// Minimum logical viewport for MT3 Province View ultrawide multi-column layout
/// (supports up to `gui_scale = 1.45` on 3440×1440 -> `2372×993`).
const PROVINCE_MULTICOL_MIN_W: i32 = 1920;
const PROVINCE_MULTICOL_MIN_H: i32 = 960;
/// Rightward drawer dock offsets when an MT3 Column-2 detail tab (placed at
/// `x = 552` to keep Column 1's right-edge side-tab buttons completely exposed)
/// is visible: clears `552 + 508 = 1060` (or `552 + 678 = 1230` for Industry)
/// plus 24px PopDisplay left-edge buttons (`unpin_everything`/`send_missionaries`)
/// and a crisp 6px gap.
const PROVINCE_TAB_STD_OFFSET: i32 = 576;
const PROVINCE_TAB_IND_OFFSET: i32 = 746;

#[derive(Clone, Copy, Debug)]
struct DrawerState {
    base_x: i32,
    base_y: i32,
}

#[derive(Default)]
struct ProvinceDockState {
    province_window: Option<(usize, bool)>,
    /// Live MT3 detail tab windows: `addr -> (dock_offset, last_shown)`.
    tabs: HashMap<usize, (i32, bool)>,
    /// Live right-side drawer windows (`buildings_window`, `institutions_window`, etc.).
    drawers: HashMap<usize, DrawerState>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();
static FALLBACK_VIEWPORT: OnceLock<Viewport> = OnceLock::new();
static VIEWPORT_LOGGED: AtomicBool = AtomicBool::new(false);
static CLAMP_ENABLED: AtomicBool = AtomicBool::new(false);
static CLAMPING_NOW: AtomicBool = AtomicBool::new(false);
static WINDOWS_CLAMPED: AtomicUsize = AtomicUsize::new(0);
static PROVINCE_MULTICOL_ACTIVE: AtomicBool = AtomicBool::new(false);
static PROVINCE_DOCK_HAS_DRAWERS: AtomicBool = AtomicBool::new(false);
static PROVINCE_DOCKING_NOW: AtomicBool = AtomicBool::new(false);
static PROVINCE_DOCK_MOVES: AtomicUsize = AtomicUsize::new(0);
static WINDOW_CATALOG: OnceLock<RwLock<HashMap<String, WindowMeta>>> = OnceLock::new();
static LOGGED_CLAMPS: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
static PROVINCE_DOCK: OnceLock<Mutex<ProvinceDockState>> = OnceLock::new();

fn window_catalog() -> &'static RwLock<HashMap<String, WindowMeta>> {
    WINDOW_CATALOG.get_or_init(|| RwLock::new(HashMap::new()))
}

fn logged_clamps() -> &'static RwLock<HashSet<String>> {
    LOGGED_CLAMPS.get_or_init(|| RwLock::new(HashSet::new()))
}

fn province_dock() -> &'static Mutex<ProvinceDockState> {
    PROVINCE_DOCK.get_or_init(|| Mutex::new(ProvinceDockState::default()))
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn apply_ini_text(cfg: &mut Config, text: &str) {
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").split(';').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "enabled" => {
                if let Some(b) = parse_bool(val) {
                    cfg.enabled = b;
                }
            }
            "expand_panels" => {
                if let Some(b) = parse_bool(val) {
                    cfg.expand_panels = b;
                }
            }
            "fix_trade_numbers" => {
                if let Some(b) = parse_bool(val) {
                    cfg.fix_trade_numbers = b;
                }
            }
            "clamp_popups" => {
                if let Some(b) = parse_bool(val) {
                    cfg.clamp_popups = b;
                }
            }
            "bottom_margin" => {
                if let Ok(m) = val.parse::<i32>() {
                    cfg.bottom_margin = m.clamp(0, 200);
                }
            }
            "topbar_margin" => {
                if let Ok(m) = val.parse::<i32>() {
                    cfg.topbar_margin = m.clamp(0, 200);
                }
            }
            "logical_height" => {
                if let Ok(h) = val.parse::<i32>() {
                    if (600..=3000).contains(&h) {
                        cfg.override_logical_h = Some(h);
                    }
                }
            }
            _ => {}
        }
    }
}

fn load_config(game_dir: &Path, user_dir: &Path, enabled_setting: bool, clamp_setting: bool) -> Config {
    let mut cfg = Config { enabled: enabled_setting, clamp_popups: clamp_setting, ..Config::default() };
    for dir in [game_dir, user_dir] {
        let path = dir.join("eu4-harmony").join("responsive_ui.ini");
        if let Ok(text) = fs::read_to_string(&path) {
            apply_ini_text(&mut cfg, &text);
            log!("responsive_ui: loaded config from {}", path.display());
        }
    }
    if let Ok(val) = std::env::var("EU4_HARMONY_RESPONSIVE_UI") {
        if let Some(b) = parse_bool(&val) {
            cfg.enabled = b;
        }
    }
    if let Ok(val) = std::env::var("EU4_HARMONY_UI_MARGIN") {
        if let Ok(m) = val.trim().parse::<i32>() {
            cfg.bottom_margin = m.clamp(0, 200);
        }
    }
    if let Ok(val) = std::env::var("EU4_HARMONY_UI_TOPBAR_MARGIN") {
        if let Ok(m) = val.trim().parse::<i32>() {
            cfg.topbar_margin = m.clamp(0, 200);
        }
    }
    if let Ok(val) = std::env::var("EU4_HARMONY_UI_CLAMP") {
        if let Some(b) = parse_bool(&val) {
            cfg.clamp_popups = b;
        }
    }
    if let Ok(val) = std::env::var("EU4_HARMONY_UI_LOGICAL_HEIGHT") {
        if let Ok(h) = val.trim().parse::<i32>() {
            if (600..=3000).contains(&h) {
                cfg.override_logical_h = Some(h);
            }
        }
    }
    cfg
}

/// Extracts `(screen_w, screen_h, gui_scale)` from EU4's `settings.txt` and/or
/// Paradox Launcher's `pdx_settings.txt` as a fallback when `.gui` splicing runs.
fn parse_game_settings_viewport(settings_txt: Option<&str>, pdx_settings_txt: Option<&str>) -> Viewport {
    let mut w = 1920i32;
    let mut h = 1080i32;
    let mut scale = 1.0f32;

    if let Some(text) = settings_txt {
        if let Some((sw, sh)) = extract_settings_size(text) {
            w = sw;
            h = sh;
        }
        if let Some(s) = extract_float_key(text, "gui_scale") {
            scale = s;
        }
    }
    if let Some(text) = pdx_settings_txt {
        if let Some((sw, sh)) = extract_pdx_resolution(text) {
            w = sw;
            h = sh;
        }
    }
    let scale = scale.clamp(0.5, 4.0);
    Viewport { logical_w: (w as f32 / scale).round() as i32, logical_h: (h as f32 / scale).round() as i32, scale, source: "settings-file" }
}

fn extract_float_key(text: &str, key: &str) -> Option<f32> {
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix(key) {
            let rest = rest.trim_start();
            if let Some(val) = rest.strip_prefix('=') {
                if let Ok(f) = val.trim().trim_matches('"').parse::<f32>() {
                    if f.is_finite() {
                        return Some(f);
                    }
                }
            }
        }
    }
    None
}

fn extract_settings_size(text: &str) -> Option<(i32, i32)> {
    let idx = text.find("size=").or_else(|| text.find("size ="))?;
    let slice = &text[idx..];
    let open = slice.find('{')?;
    let close = slice[open..].find('}')? + open;
    let body = &slice[open + 1..close];
    let x = extract_int_in_block(body, "x")?;
    let y = extract_int_in_block(body, "y")?;
    (x >= 640 && y >= 480).then_some((x, y))
}

fn extract_pdx_resolution(text: &str) -> Option<(i32, i32)> {
    // Matches `"fullscreen_resolution" = { ... "value" = "2560x1440" ... }` or
    // `"windowed_resolution" = { ... "value" = "2560x1440" ... }`.
    for key in ["\"fullscreen_resolution\"", "\"windowed_resolution\""] {
        if let Some(at) = text.find(key) {
            let slice = &text[at..text.len().min(at + 240)];
            if let Some(val_at) = slice.find("\"value\"") {
                let after = &slice[val_at + 7..];
                if let Some(q1) = after.find('"') {
                    let rest = &after[q1 + 1..];
                    if let Some(q2) = rest.find('"') {
                        if let Some((xs, ys)) = rest[..q2].split_once('x') {
                            if let (Ok(x), Ok(y)) = (xs.trim().parse::<i32>(), ys.trim().parse::<i32>()) {
                                if x >= 640 && y >= 480 {
                                    return Some((x, y));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn is_in_line_comment(text: &str, pos: usize) -> bool {
    let line_start = text[..pos].rfind('\n').map_or(0, |p| p + 1);
    text[line_start..pos].contains('#')
}

fn extract_int_in_block(body: &str, key: &str) -> Option<i32> {
    let bytes = body.as_bytes();
    let kbytes = key.as_bytes();
    let mut i = 0;
    while i + kbytes.len() < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if prev_ok && !is_in_line_comment(body, i) && bytes[i..].starts_with(kbytes) {
            let after = body[i + kbytes.len()..].trim_start();
            if let Some(val) = after.strip_prefix('=') {
                let num: String = val.trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
                if let Ok(v) = num.parse::<i32>() {
                    return Some(v);
                }
            }
        }
        i += 1;
    }
    None
}

/// Recommends a `gui_scale` (rounded to 0.05 steps) that keeps the logical
/// viewport height in the `[1080, 1440]` sweet spot with comfortable HiDPI
/// icon/font legibility.
fn recommend_gui_scale(phys_h: i32) -> f32 {
    if phys_h <= 1200 {
        return 1.0;
    }
    if phys_h <= 1440 {
        return 1.2;
    }
    if phys_h <= 1600 {
        return 1.3;
    }
    let target_logical_h = if phys_h >= 2000 { 1440.0 } else { 1200.0 };
    let raw = phys_h as f32 / target_logical_h;
    ((raw * 20.0).round() / 20.0).clamp(1.0, 2.5)
}

/// Evaluates a viewport's physical size, effective layout tier, and
/// recommended `gui_scale`.
fn assess_gui_scale(vp: Viewport) -> ScaleAssessment {
    let scale = vp.scale.clamp(0.5, 4.0);
    let phys_w = (vp.logical_w as f32 * scale).round() as i32;
    let phys_h = (vp.logical_h as f32 * scale).round() as i32;
    let tier = match vp.logical_h {
        ..=867 => ScaleTier::Cramped,
        868..=959 => ScaleTier::Compact,
        960..=1439 => ScaleTier::Responsive,
        1440..=1600 => ScaleTier::NativeHuge,
        _ => ScaleTier::Tiny,
    };
    ScaleAssessment { phys_w, phys_h, scale, tier, recommended_scale: recommend_gui_scale(phys_h) }
}

fn resolve_viewport(cfg: Config) -> Viewport {
    let mut vp = hd_textures::live_viewport()
        .map(|(logical_w, logical_h, scale)| Viewport { logical_w, logical_h, scale, source: "live-scene" })
        .unwrap_or_else(|| *FALLBACK_VIEWPORT.get().unwrap_or(&Viewport { logical_w: 1920, logical_h: 1080, scale: 1.0, source: "default" }));
    if let Some(h) = cfg.override_logical_h {
        vp.logical_h = h;
        vp.source = "override";
    }
    if !VIEWPORT_LOGGED.swap(true, Ordering::Relaxed) {
        let assessment = assess_gui_scale(vp);
        log!(
            "responsive_ui: active logical viewport {}x{} (phys ~{}x{}, scale={:.2}, tier={}, source={}, margin={}, topbar={})",
            vp.logical_w,
            vp.logical_h,
            assessment.phys_w,
            assessment.phys_h,
            vp.scale,
            assessment.tier.label(),
            vp.source,
            cfg.bottom_margin,
            cfg.topbar_margin
        );
        if matches!(assessment.tier, ScaleTier::Cramped | ScaleTier::Tiny) && (assessment.scale - assessment.recommended_scale).abs() >= 0.05 {
            log!(
                "responsive_ui: gui_scale={:.2} yields {} logical height on ~{}x{}; recommended gui_scale={:.2} for optimal layout & clarity",
                assessment.scale,
                assessment.tier.label(),
                assessment.phys_w,
                assessment.phys_h,
                assessment.recommended_scale
            );
        }
    }
    vp
}

/// Initializes responsive UI configuration and fallback settings-based viewport
/// during startup (before `.gui` splicing runs).
pub fn init(game_dir: &Path, user_dir: &Path, enabled_setting: bool, clamp_setting: bool) {
    let cfg = load_config(game_dir, user_dir, enabled_setting, clamp_setting);
    CLAMP_ENABLED.store(cfg.enabled && cfg.clamp_popups, Ordering::Release);
    let _ = CONFIG.set(cfg);
    let settings_txt = fs::read_to_string(user_dir.join("settings.txt")).ok();
    let pdx_settings_txt = fs::read_to_string(user_dir.join("pdx_settings.txt")).ok();
    let fb = parse_game_settings_viewport(settings_txt.as_deref(), pdx_settings_txt.as_deref());
    let _ = FALLBACK_VIEWPORT.set(fb);
    if !cfg.enabled {
        log!("responsive_ui: disabled by configuration");
    }
}

/// Updates live runtime popup viewport clamping when the player changes
/// `clamp_popups` in Harmony Settings (effective immediately, even in-game).
pub fn set_popup_clamping(enabled: bool) {
    let effective = enabled && CONFIG.get().is_none_or(|c| c.enabled);
    let prev = CLAMP_ENABLED.swap(effective, Ordering::AcqRel);
    if CONFIG.get().is_some() && prev != effective {
        log!("responsive_ui: popup viewport clamping {} (via Harmony settings)", if effective { "enabled" } else { "disabled" });
    }
}

/// Fast lock-free check used by `window_ordering`'s show hooks before testing
/// whether a shown window is top-level.
pub(crate) fn popup_clamping_enabled() -> bool {
    CLAMP_ENABLED.load(Ordering::Relaxed)
}

/// Fast lock-free check used by `window_ordering`'s visibility hooks before
/// updating Province View Column-3 drawer docking.
pub(crate) fn province_docking_active() -> bool {
    PROVINCE_MULTICOL_ACTIVE.load(Ordering::Relaxed)
}

/// Logs responsive UI runtime clamping and docking summary during shutdown.
pub fn log_shutdown_stats() {
    let cataloged = WINDOW_CATALOG.get().map_or(0, |c| c.read().unwrap_or_else(|e| e.into_inner()).len());
    let clamped = WINDOWS_CLAMPED.load(Ordering::Relaxed);
    let docked = PROVINCE_DOCK_MOVES.load(Ordering::Relaxed);
    if cataloged > 0 || clamped > 0 || docked > 0 {
        log!("responsive_ui: session summary: {cataloged} popup/dialog window(s) cataloged, {clamped} overflow clamp(s), {docked} province drawer dock(s)");
    }
}

/// Startup report summary line.
pub fn status_line() -> Option<String> {
    let cfg = *CONFIG.get()?;
    if !cfg.enabled {
        return Some("Responsive UI: disabled".to_string());
    }
    let vp_hint = FALLBACK_VIEWPORT.get().map_or_else(String::new, |&v| {
        let a = assess_gui_scale(v);
        if matches!(a.tier, ScaleTier::Cramped | ScaleTier::Tiny) && (a.scale - a.recommended_scale).abs() >= 0.05 {
            format!(", viewport ~{}x{} @ {:.2}x [{} -> rec {:.2}x]", v.logical_w, v.logical_h, v.scale, a.tier.label(), a.recommended_scale)
        } else {
            format!(", viewport ~{}x{} @ {:.2}x [{}]", v.logical_w, v.logical_h, v.scale, a.tier.label())
        }
    });
    Some(format!(
        "Responsive UI: enabled (panels={}, trade_fix={}, clamp={}, margin={}, topbar={}{})",
        cfg.expand_panels, cfg.fix_trade_numbers, cfg.clamp_popups, cfg.bottom_margin, cfg.topbar_margin, vp_hint
    ))
}

/// Registers dynamic `.gui` splice edits into `plan`.
pub fn plan(plan: &mut Plan) {
    let cfg = CONFIG.get().copied().unwrap_or_default();
    if !cfg.enabled {
        return;
    }

    if cfg.expand_panels {
        plan.add(
            &physfs::normalize("interface/countrydiplomacyview.gfx"),
            Addition::DynamicEdit {
                what: "defer diplomacy huge bg load until adaptive slice registration",
                edit: Arc::new(move |_path, text| Ok(transform_diplomacy_gfx(text))),
            },
        );
        for &spec in DEAD_ZONE_PANELS {
            plan.add(
                &physfs::normalize(spec.gui_path),
                Addition::DynamicEdit {
                    what: "responsive panel dead-zone expansion",
                    edit: Arc::new(move |path, text| {
                        let vp = resolve_viewport(cfg);
                        Ok(transform_dead_zone_panel(path, text, spec, vp, cfg.bottom_margin))
                    }),
                },
            );
        }
        plan.add(
            &physfs::normalize("interface/outliner.gui"),
            Addition::DynamicEdit {
                what: "responsive outliner ultrawide expansion",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_outliner_gui(text, vp, cfg.bottom_margin))
                }),
            },
        );
        plan.add(
            &physfs::normalize("common/custom_gui/ProvinceViewExtension.txt"),
            Addition::DynamicEdit {
                what: "MT3 Province View always-visible overview column",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_provinceview_extension(text, vp))
                }),
            },
        );
        plan.add(
            &physfs::normalize("interface/provinceview.gui"),
            Addition::DynamicEdit {
                what: "MT3 Province View ultrawide multi-column layout",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_provinceview_gui(text, vp))
                }),
            },
        );
    }

    if cfg.fix_trade_numbers {
        plan.add(
            &physfs::normalize("interface/countrytradeview.gui"),
            Addition::DynamicEdit {
                what: "country trade view numeric column widening",
                edit: Arc::new(move |_path, text| Ok(transform_country_trade_view(text))),
            },
        );
        plan.add(
            &physfs::normalize("interface/tradeinterface.gui"),
            Addition::DynamicEdit {
                what: "trade node interface numeric column widening",
                edit: Arc::new(move |_path, text| Ok(transform_trade_interface(text))),
            },
        );
        plan.add(
            &physfs::normalize("interface/countryeconomyview.gui"),
            Addition::DynamicEdit {
                what: "country economy view numeric value widening",
                edit: Arc::new(move |_path, text| Ok(transform_country_economy_view(text))),
            },
        );
        plan.add(
            &physfs::normalize("interface/core.gui"),
            Addition::DynamicEdit {
                what: "MT3 wide table tooltip width expansion",
                edit: Arc::new(move |_path, text| Ok(transform_core_tooltip(text))),
            },
        );
        plan.add(
            &physfs::normalize("localisation/SYS-Disp_Pop_l_english.yml"),
            Addition::DynamicEdit {
                what: "MT3-CN population tooltip 6-column table alignment",
                edit: Arc::new(move |_path, text| Ok(transform_disp_pop_loc(text))),
            },
        );
        plan.add(
            &physfs::normalize("localisation/000_Province_View_l_english.yml"),
            Addition::DynamicEdit {
                what: "MT3-CN province tax row spacer alignment",
                edit: Arc::new(move |_path, text| Ok(transform_province_view_loc(text))),
            },
        );
        plan.add(
            &physfs::normalize("interface/speed_controls.gui"),
            Addition::DynamicEdit {
                what: "MT3-CN duplicate date day suffix cleanup",
                edit: Arc::new(move |_path, text| Ok(transform_speed_controls_gui(text))),
            },
        );
    }

    if cfg.expand_panels {
        plan.add(
            &physfs::normalize("interface/mtui_atlas_budget.gfx"),
            Addition::DynamicEdit {
                what: "MT3 Atlas budget button sprite scaling support",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_atlas_budget_gfx(text, vp))
                }),
            },
        );
    }

    if cfg.expand_panels || cfg.clamp_popups {
        plan.add(
            &physfs::normalize("interface/topbar.gui"),
            Addition::DynamicEdit {
                what: "MT3 Atlas scaling and topbar clearance",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_topbar_atlas(text, vp, cfg.expand_panels))
                }),
            },
        );
    }
    // Always catalog top-level popup geometry (read-only; PhysFS rewinds the
    // handle unchanged) so enabling `clamp_popups` mid-game works immediately.
    plan.add_to_every(
        "interface/",
        ".gui",
        wants_window_catalog,
        Addition::DynamicEdit {
            what: "catalog top-level popup window geometry for viewport clamping",
            edit: Arc::new(move |_path, text| {
                record_gui_windows(text);
                Ok(text.to_string())
            }),
        },
    );
}

/// Finds the matching `}` for an opening `{` at `open_idx` while skipping `#`
/// line comments and quoted strings.
fn find_matching_brace(text: &str, open_idx: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'#' if !in_str => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'"' => in_str = !in_str,
            b'{' if !in_str => depth += 1,
            b'}' if !in_str => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[derive(Clone, Debug)]
struct IfResSpan {
    start: usize,
    open: usize,
    close: usize,
    min_h: Option<i32>,
    max_h: Option<i32>,
    parent_name: Option<String>,
}

/// Scans `text[scope_open + 1..scope_close]` for `if_resolution = { ... }`
/// blocks while tracking the enclosing widget's `name = "..."`, skipping `#`
/// line comments and string literals.
fn find_if_resolution_blocks_in_scope(text: &str, scope_open: usize, scope_close: usize) -> Vec<IfResSpan> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let needle = b"if_resolution";
    // Stack of `(open_brace, direct_name)` for ancestor blocks inside scope.
    let mut stack: Vec<(usize, Option<String>)> = vec![(scope_open, extract_direct_name(&text[scope_open + 1..scope_close]))];
    let mut i = scope_open + 1;
    let mut in_str = false;
    while i < scope_close {
        if bytes[i] == b'#' && !in_str {
            while i < scope_close && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str && bytes[i] == b'{' {
            let direct = find_matching_brace(text, i).and_then(|c| extract_direct_name(&text[i + 1..c]));
            stack.push((i, direct));
            i += 1;
            continue;
        }
        if !in_str && bytes[i] == b'}' {
            if stack.len() > 1 {
                stack.pop();
            }
            i += 1;
            continue;
        }
        if !in_str && bytes[i..].starts_with(needle) {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after_idx = i + needle.len();
            let next_ok = after_idx >= scope_close || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
            if prev_ok && next_ok {
                let mut j = after_idx;
                while j < scope_close && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < scope_close && bytes[j] == b'=' {
                    j += 1;
                    while j < scope_close && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < scope_close && bytes[j] == b'{' {
                        if let Some(close) = find_matching_brace(text, j) {
                            let body = &text[j + 1..close];
                            let parent_name = stack.last().and_then(|(_, n)| n.clone());
                            out.push(IfResSpan {
                                start: i,
                                open: j,
                                close,
                                min_h: extract_int_in_block(body, "min_height"),
                                max_h: extract_int_in_block(body, "max_height"),
                                parent_name,
                            });
                            i = close + 1;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Extracts `key = { x = X y = Y }` inside `body` (case-insensitive key) and
/// returns `(value_y_start, value_y_end, x, y)` offsets relative to `body`.
fn find_xy_pair(body: &str, key: &str) -> Option<(usize, usize, i32, i32)> {
    let lower = body.to_ascii_lowercase();
    let klower = key.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if !prev_ok || is_in_line_comment(body, abs) {
            continue;
        }
        let after = body[off..].trim_start();
        let Some(after_eq) = after.strip_prefix('=') else { continue };
        let after_eq = after_eq.trim_start();
        if !after_eq.starts_with('{') {
            continue;
        }
        let open = body.len() - after_eq.len();
        let close = find_matching_brace(body, open)?;
        let inner = &body[open + 1..close];
        let x = extract_int_in_block(inner, "x")?;
        let (y_start_rel, y_end_rel, y) = find_int_span_in_block(inner, "y")?;
        return Some((open + 1 + y_start_rel, open + 1 + y_end_rel, x, y));
    }
    None
}

fn find_int_span_in_block(body: &str, key: &str) -> Option<(usize, usize, i32)> {
    let bytes = body.as_bytes();
    let kbytes = key.as_bytes();
    let mut i = 0;
    while i + kbytes.len() < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if prev_ok && !is_in_line_comment(body, i) && bytes[i..].starts_with(kbytes) {
            let mut j = i + kbytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let start = j;
                if j < bytes.len() && bytes[j] == b'-' {
                    j += 1;
                }
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start {
                    if let Ok(v) = body[start..j].parse::<i32>() {
                        return Some((start, j, v));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_quoted_value(body: &str, key: &str) -> Option<(usize, usize, String)> {
    let lower = body.to_ascii_lowercase();
    let klower = key.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if !prev_ok || is_in_line_comment(body, abs) {
            continue;
        }
        let mut j = off;
        while j < body.len() && body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < body.len() && body.as_bytes()[j] == b'=' {
            j += 1;
            while j < body.len() && body.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < body.len() && body.as_bytes()[j] == b'"' {
                let start = j + 1;
                if let Some(end_rel) = body[start..].find('"') {
                    let end = start + end_rel;
                    return Some((start, end, body[start..end].to_string()));
                }
            }
        }
    }
    None
}

fn only_whitespace_and_comments(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

/// Applies non-overlapping `(start, end, replacement)` byte edits to `text`.
fn apply_byte_edits(text: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    if edits.is_empty() {
        return text.to_string();
    }
    edits.sort_by_key(|(s, e, _)| (*s, *e));
    let mut out = String::with_capacity(text.len() + 256);
    let mut cur = 0usize;
    for (s, e, rep) in edits {
        if s < cur || e < s || e > text.len() {
            continue;
        }
        out.push_str(&text[cur..s]);
        out.push_str(&rep);
        cur = e;
    }
    out.push_str(&text[cur..]);
    out
}

/// Removes `legacy_lazy_load = no` from `GFX_country_diplomacy_view_bg_bottom_huge`
/// in `countrydiplomacyview.gfx` so the texture loads lazily after
/// `countrydiplomacyview.gui` registers its GPU vertical slice.
fn transform_diplomacy_gfx(text: &str) -> String {
    let Some((open, close)) = find_named_block(text, "spriteType", "GFX_country_diplomacy_view_bg_bottom_huge") else {
        return text.to_string();
    };
    let body = &text[open + 1..close];
    let lower = body.to_ascii_lowercase();
    let Some(pos) = lower.find("legacy_lazy_load") else {
        return text.to_string();
    };
    let line_start = body[..pos].rfind('\n').map_or(0, |p| p + 1);
    if body[line_start..pos].contains('#') {
        return text.to_string();
    }
    let line_end = body[pos..].find('\n').map_or(body.len(), |p| pos + p + 1);
    log!("responsive_ui: countrydiplomacyview.gfx deferred eager load of GFX_country_diplomacy_view_bg_bottom_huge");
    apply_byte_edits(text, vec![(open + 1 + line_start, open + 1 + line_end, String::new())])
}

/// Adapts all paired `(max_height = 1439, min_height = 1440)` `if_resolution`
/// blocks inside `spec.main_window` using exact `_huge - delta` geometry,
/// syncs both `*_scaling_large_min_inc` and `*_scaling_huge_min_inc` (immune to
/// whether C++ checks logical or physical screen height), and registers GPU
/// vertical slices for every matching `_huge` background texture.
fn transform_dead_zone_panel(path: &str, text: &str, spec: DeadZonePanelSpec, vp: Viewport, bottom_margin: i32) -> String {
    let avail_h = vp.logical_h - bottom_margin;
    let large_bottom = spec.bg_screen_top + spec.primary_large_h as i32;
    let huge_bottom = spec.bg_screen_top + spec.primary_huge_h as i32;
    // Adapt across `868..1439` whenever the viewport either has room to expand
    // past `_large` (`avail_h > large_bottom + 20`, e.g. `gui_scale = 1.20`) OR
    // is shorter than `_large` (`avail_h < large_bottom`, e.g. `gui_scale = 1.40`
    // where unadapted `_large` panels would overflow off the bottom edge).
    let needs_expand = avail_h > large_bottom + 20;
    let needs_shrink = vp.logical_h >= 868 && avail_h < large_bottom;
    if vp.logical_h >= 1440 || (!needs_expand && !needs_shrink) || huge_bottom <= large_bottom {
        return text.to_string();
    }
    let min_safe_h = spec.bg_rules.first().map_or(640, |r| r.bottom_keep as i32 + 220);
    let target_primary_h = (avail_h - spec.bg_screen_top).clamp(min_safe_h, spec.primary_huge_h as i32);
    let bg_delta = spec.primary_huge_h as i32 - target_primary_h;
    if bg_delta < 0 {
        return text.to_string();
    }
    let shrink_below_large = (spec.primary_large_h as i32 - target_primary_h).max(0);

    let Some((win_open, win_close)) = find_named_block(text, "windowType", spec.main_window) else {
        return text.to_string();
    };
    let win_body = &text[win_open + 1..win_close];
    let skip_ranges: Vec<(usize, usize)> = spec
        .skip_subwindows
        .iter()
        .filter_map(|&sub| find_named_block(win_body, "windowType", sub).map(|(o, c)| (win_open + 1 + o, win_open + 1 + c)))
        .collect();

    let spans = find_if_resolution_blocks_in_scope(text, win_open, win_close);
    let has_dead_zone_pair = spans.windows(2).any(|pair| {
        let a = &pair[0];
        let b = &pair[1];
        a.max_h == Some(1439)
            && b.min_h == Some(1440)
            && only_whitespace_and_comments(&text[a.close + 1..b.start])
            && !skip_ranges.iter().any(|&(s, e)| a.start >= s && b.close <= e)
    });
    if !has_dead_zone_pair {
        return text.to_string();
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut bg_swapped = 0usize;
    let mut coords_scaled = 0usize;

    let widget_delta = match spec.scaling_inc {
        None => bg_delta,
        Some(rule) if rule.keep_inc_constant => {
            if let Some(inc_y) = rule.huge_inc_y {
                // Lower `x` to 868 on both `large` and `huge` so EU4 C++ enters
                // its `_huge` branch and binds the GPU-sliced `_huge` background
                // instead of reverting the sprite back to `_large` at runtime.
                for name in [rule.large_name, rule.huge_name] {
                    if push_named_block_xy_edits(text, "positionType", name, "position", 868, inc_y, &mut edits) {
                        coords_scaled += 1;
                    }
                }
            }
            bg_delta
        }
        Some(rule) => {
            let (inc_new, rem) = match rule.huge_inc_y {
                Some(huge_inc) => {
                    let inc_new = (huge_inc - bg_delta).max(0);
                    (inc_new, bg_delta - (huge_inc - inc_new))
                }
                None => (0, bg_delta),
            };
            for name in [rule.large_name, rule.huge_name] {
                if push_named_block_xy_edits(text, "positionType", name, "position", 868, inc_new, &mut edits) {
                    coords_scaled += 1;
                }
            }
            rem
        }
    };

    let mut idx = 0;
    while idx + 1 < spans.len() {
        let a = &spans[idx];
        let b = &spans[idx + 1];
        if a.max_h == Some(1439) && b.min_h == Some(1440) && only_whitespace_and_comments(&text[a.close + 1..b.start]) {
            let in_skipped = skip_ranges.iter().any(|&(s, e)| a.start >= s && b.close <= e);
            if !in_skipped {
                let body_a = &text[a.open + 1..a.close];
                let body_b = &text[b.open + 1..b.close];
                let base_a = a.open + 1;
                let parent = a.parent_name.as_deref().unwrap_or("");

                if let (Some((ya_s, ya_e, xa, ya)), Some((_, _, xb, yb))) = (find_xy_pair(body_a, "size"), find_xy_pair(body_b, "size")) {
                    if ya != yb {
                        if xa != xb {
                            push_xy_x_edit(body_a, base_a, "size", xb, &mut edits);
                        }
                        let ny = if spec.keep_huge_size_widgets.iter().any(|w| w.eq_ignore_ascii_case(parent)) {
                            yb
                        } else {
                            let low = if shrink_below_large > 0 { (ya - shrink_below_large - 80).max(56) } else { ya.min(yb) };
                            (yb - widget_delta).clamp(low, ya.max(yb))
                        };
                        edits.push((base_a + ya_s, base_a + ya_e, ny.to_string()));
                        coords_scaled += 1;
                    }
                }
                if let (Some((ya_s, ya_e, xa, ya)), Some((_, _, xb, yb))) = (find_xy_pair(body_a, "position"), find_xy_pair(body_b, "position")) {
                    if ya != yb {
                        if xa != xb {
                            push_xy_x_edit(body_a, base_a, "position", xb, &mut edits);
                        }
                        let ny = if spec.keep_huge_pos_widgets.iter().any(|w| w.eq_ignore_ascii_case(parent)) {
                            yb
                        } else {
                            let low = if shrink_below_large > 0 { (ya - shrink_below_large - 80).max(0) } else { ya.min(yb) };
                            (yb - widget_delta).clamp(low, ya.max(yb))
                        };
                        edits.push((base_a + ya_s, base_a + ya_e, ny.to_string()));
                        coords_scaled += 1;
                    }
                }
                if let (Some((sa_s, sa_e, sprite_a)), Some((_, _, sprite_b))) =
                    (extract_quoted_value(body_a, "spriteType"), extract_quoted_value(body_b, "spriteType"))
                {
                    if let Some(rule) =
                        spec.bg_rules.iter().find(|r| r.large_sprite.eq_ignore_ascii_case(&sprite_a) && r.huge_sprite.eq_ignore_ascii_case(&sprite_b))
                    {
                        let target_h = (rule.huge_h as i32 - bg_delta).clamp((rule.bottom_keep + 96) as i32, rule.huge_h as i32) as u32;
                        if target_h < rule.huge_h {
                            hd_textures::register_adaptive_bg(
                                rule.huge_tex_stem,
                                AdaptiveBgSpec { orig_w: rule.orig_w, orig_h: rule.huge_h, target_h, bottom_keep: rule.bottom_keep },
                            );
                        }
                        edits.push((base_a + sa_s, base_a + sa_e, rule.huge_sprite.to_string()));
                        bg_swapped += 1;
                    }
                }
            }
            idx += 2;
            continue;
        }
        idx += 1;
    }

    // In `macrobuildinterface_override.gui`, `states_tab_edicts`'s listbox has no
    // `if_resolution` and previously relied on `macrobuildview_scaling_large_min_inc`.
    // Now that C++ scaling is zeroed, match its height to `states_tab_states`.
    if spec.main_window == "macro_build_interface" {
        if let Some((tab_o, tab_c)) = find_named_block(win_body, "windowType", "states_tab_edicts") {
            let tab_body = &win_body[tab_o + 1..tab_c];
            if let Some((lb_o, lb_c)) = find_named_block(tab_body, "smoothListboxType", "listbox") {
                let target_h = (1035 - widget_delta).clamp(415, 1035);
                if push_xy_y_edit(&tab_body[lb_o + 1..lb_c], win_open + 1 + tab_o + 1 + lb_o + 1, "size", target_h, &mut edits) {
                    coords_scaled += 1;
                }
            }
        }
    }

    if !edits.is_empty() {
        log!(
            "responsive_ui: {path} adapted for logical_h={} (target_bg_h={}, bg_delta={}, widget_delta={}): {} coord/size rule(s), {} adaptive bg(s)",
            vp.logical_h,
            target_primary_h,
            bg_delta,
            widget_delta,
            coords_scaled,
            bg_swapped
        );
    }
    apply_byte_edits(text, edits)
}

/// Extracts the first `name = "..."` at brace depth 0 inside `body` (ignoring
/// comments and nested child blocks).
fn extract_direct_name(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' if !in_str => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'"' => {
                in_str = !in_str;
                i += 1;
                continue;
            }
            b'{' if !in_str => {
                depth += 1;
                i += 1;
                continue;
            }
            b'}' if !in_str => {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0 && !in_str && i + 4 <= bytes.len() && bytes[i..i + 4].eq_ignore_ascii_case(b"name") {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let next_ok = i + 4 >= bytes.len() || !(bytes[i + 4].is_ascii_alphanumeric() || bytes[i + 4] == b'_');
            if prev_ok && next_ok {
                let mut j = i + 4;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        let start = j + 1;
                        if let Some(end_rel) = body[start..].find('"') {
                            return Some(body[start..start + end_rel].to_string());
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Finds a named block of `kind` (`windowType`, `positionType`,
/// `instantTextBoxType`, `guiButtonType`, `iconType`, `listboxType`, ...) and
/// returns `(open_brace, close_brace)` byte indices in `text`.
fn find_named_block(text: &str, kind: &str, target_name: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let klower = kind.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if !prev_ok || is_in_line_comment(text, abs) {
            continue;
        }
        let mut j = off;
        while j < text.len() && text.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= text.len() || text.as_bytes()[j] != b'=' {
            continue;
        }
        j += 1;
        while j < text.len() && text.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= text.len() || text.as_bytes()[j] != b'{' {
            continue;
        }
        let Some(close) = find_matching_brace(text, j) else { continue };
        let body = &text[j + 1..close];
        if extract_direct_name(body).as_deref() == Some(target_name) {
            return Some((j, close));
        }
    }
    None
}

fn push_named_block_xy_edits(text: &str, kind: &str, name: &str, prop: &str, new_x: i32, new_y: i32, edits: &mut Vec<(usize, usize, String)>) -> bool {
    let Some((open, close)) = find_named_block(text, kind, name) else {
        return false;
    };
    let body = &text[open + 1..close];
    let base = open + 1;
    let x_ok = push_xy_x_edit(body, base, prop, new_x, edits);
    let y_ok = push_xy_y_edit(body, base, prop, new_y, edits);
    x_ok || y_ok
}

/// Replaces `x` inside `prop = { x = ... y = ... }` within `block_body`
/// (relative byte range) and pushes to `edits` using `base_offset`.
fn push_xy_x_edit(block_body: &str, base_offset: usize, prop: &str, new_x: i32, edits: &mut Vec<(usize, usize, String)>) -> bool {
    let lower = block_body.to_ascii_lowercase();
    let klower = prop.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let line_start = block_body[..abs].rfind('\n').map_or(0, |p| p + 1);
        if !prev_ok || block_body[line_start..abs].contains('#') {
            continue;
        }
        let after = block_body[off..].trim_start();
        let Some(after_eq) = after.strip_prefix('=') else { continue };
        let after_eq = after_eq.trim_start();
        if !after_eq.starts_with('{') {
            continue;
        }
        let open = block_body.len() - after_eq.len();
        let Some(close) = find_matching_brace(block_body, open) else { continue };
        let inner = &block_body[open + 1..close];
        if let Some((xs, xe, _)) = find_int_span_in_block(inner, "x") {
            edits.push((base_offset + open + 1 + xs, base_offset + open + 1 + xe, new_x.to_string()));
            return true;
        }
    }
    false
}

fn push_xy_y_edit(block_body: &str, base_offset: usize, prop: &str, new_y: i32, edits: &mut Vec<(usize, usize, String)>) -> bool {
    if let Some((ys, ye, _, _)) = find_xy_pair(block_body, prop) {
        edits.push((base_offset + ys, base_offset + ye, new_y.to_string()));
        return true;
    }
    false
}

fn push_int_prop_edit(block_body: &str, base_offset: usize, prop: &str, new_val: i32, edits: &mut Vec<(usize, usize, String)>) -> bool {
    let lower = block_body.to_ascii_lowercase();
    let klower = prop.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let line_start = block_body[..abs].rfind('\n').map_or(0, |p| p + 1);
        if !prev_ok || block_body[line_start..abs].contains('#') {
            continue;
        }
        let mut j = off;
        while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < block_body.len() && block_body.as_bytes()[j] == b'=' {
            j += 1;
            while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            let start = j;
            if j < block_body.len() && block_body.as_bytes()[j] == b'-' {
                j += 1;
            }
            while j < block_body.len() && block_body.as_bytes()[j].is_ascii_digit() {
                j += 1;
            }
            if j > start {
                edits.push((base_offset + start, base_offset + j, new_val.to_string()));
                return true;
            }
        }
    }
    false
}

fn find_float_span_in_block(block_body: &str, prop: &str) -> Option<(usize, usize, f32)> {
    let lower = block_body.to_ascii_lowercase();
    let klower = prop.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let line_start = block_body[..abs].rfind('\n').map_or(0, |p| p + 1);
        if !prev_ok || block_body[line_start..abs].contains('#') {
            continue;
        }
        let mut j = off;
        while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < block_body.len() && block_body.as_bytes()[j] == b'=' {
            j += 1;
            while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            let start = j;
            if j < block_body.len() && block_body.as_bytes()[j] == b'-' {
                j += 1;
            }
            while j < block_body.len() && (block_body.as_bytes()[j].is_ascii_digit() || block_body.as_bytes()[j] == b'.') {
                j += 1;
            }
            if j > start {
                if let Ok(v) = block_body[start..j].parse::<f32>() {
                    if v.is_finite() {
                        return Some((start, j, v));
                    }
                }
            }
        }
    }
    None
}

fn push_float_prop_edit(block_body: &str, base_offset: usize, prop: &str, new_val: &str, edits: &mut Vec<(usize, usize, String)>) -> bool {
    if let Some((start, end, _)) = find_float_span_in_block(block_body, prop) {
        edits.push((base_offset + start, base_offset + end, new_val.to_string()));
        return true;
    }
    false
}

fn push_quoted_prop_edit(block_body: &str, base_offset: usize, prop: &str, expected: &str, new_val: &str, edits: &mut Vec<(usize, usize, String)>) -> bool {
    if let Some((s, e, cur)) = extract_quoted_value(block_body, prop) {
        if cur == expected {
            edits.push((base_offset + s, base_offset + e, new_val.to_string()));
            return true;
        }
    }
    false
}

fn push_ident_prop_edit(block_body: &str, base_offset: usize, prop: &str, new_val: &str, edits: &mut Vec<(usize, usize, String)>) -> bool {
    let lower = block_body.to_ascii_lowercase();
    let klower = prop.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let line_start = block_body[..abs].rfind('\n').map_or(0, |p| p + 1);
        if !prev_ok || block_body[line_start..abs].contains('#') {
            continue;
        }
        let mut j = off;
        while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < block_body.len() && block_body.as_bytes()[j] == b'=' {
            j += 1;
            while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            let start = j;
            while j < block_body.len() && (block_body.as_bytes()[j].is_ascii_alphanumeric() || block_body.as_bytes()[j] == b'_') {
                j += 1;
            }
            if j > start {
                if !block_body[start..j].eq_ignore_ascii_case(new_val) {
                    edits.push((base_offset + start, base_offset + j, new_val.to_string()));
                    return true;
                }
                return false;
            }
        }
    }
    false
}

/// Widens cramped numeric columns in `countrytradeview.gui` (`trade_node_item`,
/// sort headers in `trade_node_list_window`, and top stat value boxes) so MT3
/// trade power and trade value numbers never truncate.
fn transform_country_trade_view(text: &str) -> String {
    let mut edits = Vec::new();

    if let Some((win_o, win_c)) = find_named_block(text, "windowType", "trade_node_item") {
        let win_body = &text[win_o + 1..win_c];
        let base = win_o + 1;
        // Reclaim the 16px dead gap between `location` (2..118) and `trader_mission` (134)
        // and widen `total_power` (40->54), `current_power` (40->52), `current_value` (55->57).
        for (kind, name, new_x, new_w) in [
            ("instantTextBoxType", "location", Some(0), Some(112)),
            ("iconType", "trader_mission", Some(114), None),
            ("iconType", "income_indicator", Some(144), None),
            ("instantTextBoxType", "income", Some(168), Some(56)),
            ("instantTextBoxType", "total_power", Some(224), Some(54)),
            ("instantTextBoxType", "current_power", Some(278), Some(52)),
            ("instantTextBoxType", "current_value", Some(330), Some(57)),
        ] {
            if let Some((o, c)) = find_named_block(win_body, kind, name) {
                let b = &win_body[o + 1..c];
                if let Some(x) = new_x {
                    push_xy_x_edit(b, base + o + 1, "position", x, &mut edits);
                }
                if let Some(w) = new_w {
                    push_int_prop_edit(b, base + o + 1, "maxWidth", w, &mut edits);
                }
            }
        }
    }

    if let Some((win_o, win_c)) = find_named_block(text, "windowType", "trade_node_list_window") {
        let win_body = &text[win_o + 1..win_c];
        let base = win_o + 1;
        for (name, new_x) in [
            ("sort_trader", 162),
            ("sort_income_indicator", 194),
            ("sort_income", 222),
            ("sort_total_power", 283),
            ("sort_current_power", 336),
            ("sort_current_value", 382),
        ] {
            if let Some((o, c)) = find_named_block(win_body, "guiButtonType", name) {
                push_xy_x_edit(&win_body[o + 1..c], base + o + 1, "position", new_x, &mut edits);
            }
        }
    }

    // Widen top-left and top-right summary value boxes (keeping right edges fixed).
    for (name, new_x, new_w) in [
        ("trade_efficiency_value", 185, 80),
        ("trade_range_value", 185, 80),
        ("trade_steering_value", 185, 80),
        ("mercantilism_value", 185, 80),
        ("privateer_value", 185, 80),
        ("trade_income_from_trade_value", 354, 140),
    ] {
        if let Some((o, c)) = find_named_block(text, "instantTextBoxType", name) {
            let b = &text[o + 1..c];
            push_xy_x_edit(b, o + 1, "position", new_x, &mut edits);
            push_int_prop_edit(b, o + 1, "maxWidth", new_w, &mut edits);
        }
    }

    if !edits.is_empty() {
        log!("responsive_ui: countrytradeview.gui widened {} trade numeric field/header properties", edits.len());
    }
    apply_byte_edits(text, edits)
}

/// Widens cramped numeric columns in `tradeinterface.gui` (`trade_power_item`
/// ship power / power columns and piracy/light-ship counters).
fn transform_trade_interface(text: &str) -> String {
    let mut edits = Vec::new();
    if let Some((win_o, win_c)) = find_named_block(text, "windowType", "trade_power_item") {
        let win_body = &text[win_o + 1..win_c];
        let base = win_o + 1;
        for (name, new_x, new_w) in [("ship_power", 382, 56), ("province_power", 438, 64), ("competition_modifier", 502, 64), ("current_power", 566, 68)] {
            if let Some((o, c)) = find_named_block(win_body, "instantTextBoxType", name) {
                let b = &win_body[o + 1..c];
                push_xy_x_edit(b, base + o + 1, "position", new_x, &mut edits);
                push_int_prop_edit(b, base + o + 1, "maxWidth", new_w, &mut edits);
            }
        }
    }
    if !edits.is_empty() {
        log!("responsive_ui: tradeinterface.gui widened {} trade power column properties", edits.len());
    }
    apply_byte_edits(text, edits)
}

/// Widens cramped income/expense listboxes, totals, balance (`vic_36`), and
/// indicator boxes in `countryeconomyview.gui` so large MT3 numbers never clip.
fn transform_country_economy_view(text: &str) -> String {
    let mut edits = Vec::new();
    if let Some((win_o, win_c)) = find_named_block(text, "windowType", "countryeconomyview") {
        let win_body = &text[win_o + 1..win_c];
        let base = win_o + 1;
        // Widen `incomes_listbox` (180 -> 230px; stops clipping right-aligned item values).
        if let Some((o, c)) = find_named_block(win_body, "listboxType", "incomes_listbox") {
            let b = &win_body[o + 1..c];
            if find_xy_pair(b, "size").is_some_and(|(_, _, x, _)| x == 180) {
                push_xy_x_edit(b, base + o + 1, "size", 230, &mut edits);
            }
        }
        // Separate overlapping total labels/values while preserving exact original
        // right/left alignment edges, and widen `vic_36` `balance` (+32px).
        for (name, old_x, new_x, old_w, new_w) in [
            ("incomes_total_text", 38, 38, 140, 122),
            ("incomes_total", 143, 133, 100, 110),
            ("expences_total_text", 283, 283, 140, 122),
            ("expenses_total", 388, 378, 100, 110),
            ("balance_title", 290, 290, 92, 74),
            ("balance", 380, 348, 104, 136),
            ("inflation_info", 190, 181, 77, 96),
            ("war_exhaustion", 80, 72, 64, 80),
            ("development_base", 194, 185, 66, 84),
        ] {
            if let Some((o, c)) = find_named_block(win_body, "instantTextBoxType", name) {
                let b = &win_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == old_x) && extract_int_in_block(b, "maxWidth") == Some(old_w) {
                    if new_x != old_x {
                        push_xy_x_edit(b, base + o + 1, "position", new_x, &mut edits);
                    }
                    push_int_prop_edit(b, base + o + 1, "maxWidth", new_w, &mut edits);
                }
            }
        }
    }
    if let Some((win_o, win_c)) = find_named_block(text, "windowType", "countryeconomyview_listitem") {
        let win_body = &text[win_o + 1..win_c];
        let base = win_o + 1;
        if let Some((o, c)) = find_named_block(win_body, "instantTextBoxType", "name") {
            let b = &win_body[o + 1..c];
            if extract_int_in_block(b, "maxWidth") == Some(200) {
                push_int_prop_edit(b, base + o + 1, "maxWidth", 142, &mut edits);
            }
        }
        if let Some((o, c)) = find_named_block(win_body, "instantTextBoxType", "value") {
            let b = &win_body[o + 1..c];
            // Preserve exact original right edge (`170 + 54 == 136 + 88 == 224`).
            if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == 170) && extract_int_in_block(b, "maxWidth") == Some(54) {
                push_xy_x_edit(b, base + o + 1, "position", 136, &mut edits);
                push_int_prop_edit(b, base + o + 1, "maxWidth", 88, &mut edits);
            }
        }
    }
    if !edits.is_empty() {
        log!("responsive_ui: countryeconomyview.gui widened {} numeric/listbox properties", edits.len());
    }
    apply_byte_edits(text, edits)
}

/// Expands `outliner_configuration` height smoothly on tall logical screens,
/// widens `outliner_configuration` on ultrawide displays, and reclaims unused
/// horizontal width inside MT3's 306px Outliner rows so Chinese names don't clip.
fn transform_outliner_gui(text: &str, vp: Viewport, bottom_margin: i32) -> String {
    let mut edits = Vec::new();
    let target_h = (vp.logical_h - bottom_margin - 260).clamp(400, 680);
    let wide = vp.logical_w >= PROVINCE_MULTICOL_MIN_W;

    if let Some((win_o, win_c)) = find_named_block(text, "windowType", "outliner_configuration") {
        let win_body = &text[win_o + 1..win_c];
        let base = win_o + 1;
        if target_h > 420 {
            push_xy_y_edit(win_body, base, "size", target_h, &mut edits);
            if let Some((o, c)) = find_named_block(win_body, "listboxType", "outliner_configuration_list") {
                push_xy_y_edit(&win_body[o + 1..c], base + o + 1, "size", target_h - 44, &mut edits);
            }
            if let Some((o, c)) = find_named_block(win_body, "guiButtonType", "close_button") {
                push_xy_y_edit(&win_body[o + 1..c], base + o + 1, "position", target_h - 32, &mut edits);
            }
        }
        if wide && find_xy_pair(win_body, "size").is_some_and(|(_, _, x, _)| x == 205) {
            push_xy_x_edit(win_body, base, "size", 260, &mut edits);
            push_xy_x_edit(win_body, base, "position", -560, &mut edits);
            if let Some((o, c)) = find_named_block(win_body, "listboxType", "outliner_configuration_list") {
                push_xy_x_edit(&win_body[o + 1..c], base + o + 1, "size", 200, &mut edits);
            }
            if let Some((o, c)) = find_named_block(win_body, "guiButtonType", "close_button") {
                push_xy_x_edit(&win_body[o + 1..c], base + o + 1, "position", 55, &mut edits);
            }
        }
    }

    if wide {
        if let Some((cfg_o, cfg_c)) = find_named_block(text, "windowType", "outliner_configuration_entry") {
            let cfg_body = &text[cfg_o + 1..cfg_c];
            if let Some((o, c)) = find_named_block(cfg_body, "instantTextBoxType", "outliner_list_text") {
                let b = &cfg_body[o + 1..c];
                if extract_int_in_block(b, "maxWidth") == Some(172) {
                    push_int_prop_edit(b, cfg_o + 1 + o + 1, "maxWidth", 215, &mut edits);
                }
            }
        }
        // Only widen outliner entry textboxes when the outliner container itself is
        // MT3's widened >= 300px frame (leaves vanilla 256px outliner untouched).
        let is_wide_outliner = find_named_block(text, "windowType", "outliner")
            .and_then(|(o, c)| find_xy_pair(&text[o + 1..c], "size"))
            .is_some_and(|(_, _, x, _)| x >= 300);
        if is_wide_outliner {
            for (win_name, old_w, new_w) in [
                ("outliner_province_entry", 154, 214),
                ("outliner_siege_entry", 154, 214),
                ("outliner_combat_entry", 154, 214),
                ("outliner_buildarmy_entry", 154, 214),
                ("outliner_buildnavy_entry", 154, 214),
                ("outliner_buildcolony_entry", 154, 214),
                ("outliner_unit_entry", 154, 214),
                ("outliner_merchant_entry", 110, 171),
                ("outliner_header_entry", 180, 256),
            ] {
                if let Some((wo, wc)) = find_named_block(text, "windowType", win_name) {
                    let wb = &text[wo + 1..wc];
                    if let Some((o, c)) = find_named_block(wb, "instantTextBoxType", "entry_text") {
                        let tb = &wb[o + 1..c];
                        if extract_int_in_block(tb, "maxWidth") == Some(old_w) {
                            push_int_prop_edit(tb, wo + 1 + o + 1, "maxWidth", new_w, &mut edits);
                        }
                    }
                }
            }
        }
    }

    if !edits.is_empty() {
        log!("responsive_ui: outliner.gui applied {} layout expansion edit(s) (cfg_h={target_h}px, wide={wide})", edits.len());
    }
    apply_byte_edits(text, edits)
}

/// Finds a `custom_window = { name = <target_name> ... }` block in Paradox
/// script syntax (unquoted or quoted `name`) and returns `(open_brace, close_brace)`.
fn find_custom_window_block(text: &str, target_name: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = "custom_window";
    let mut off = 0;
    while let Some(pos) = lower[off..].find(needle) {
        let abs = off + pos;
        off = abs + needle.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if !prev_ok || is_in_line_comment(text, abs) {
            continue;
        }
        let mut j = off;
        while j < text.len() && text.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= text.len() || text.as_bytes()[j] != b'=' {
            continue;
        }
        j += 1;
        while j < text.len() && text.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= text.len() || text.as_bytes()[j] != b'{' {
            continue;
        }
        let Some(close) = find_matching_brace(text, j) else { continue };
        let body = &text[j + 1..close];
        let props = extract_direct_window_props(body);
        if props.get("name").is_some_and(|n| n.eq_ignore_ascii_case(target_name)) {
            return Some((j, close));
        }
    }
    None
}

/// Keeps MT3's `province_tab1` (Overview) always visible on ultrawide displays
/// (`logical_w >= 1920 && logical_h >= 1000`) so clicking Tab 2/3/4/5/6/11
/// opens Column 2 beside Overview instead of hiding Overview.
fn transform_provinceview_extension(text: &str, vp: Viewport) -> String {
    if vp.logical_w < PROVINCE_MULTICOL_MIN_W || vp.logical_h < PROVINCE_MULTICOL_MIN_H {
        return text.to_string();
    }
    let Some((win_o, win_c)) = find_custom_window_block(text, "province_tab1") else {
        return text.to_string();
    };
    let body = &text[win_o + 1..win_c];
    let lower = body.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find("potential") {
        let abs = off + pos;
        off = abs + "potential".len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if !prev_ok || is_in_line_comment(body, abs) {
            continue;
        }
        let mut j = off;
        while j < body.len() && body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= body.len() || body.as_bytes()[j] != b'=' {
            continue;
        }
        j += 1;
        while j < body.len() && body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= body.len() || body.as_bytes()[j] != b'{' {
            continue;
        }
        let Some(pot_c) = find_matching_brace(body, j) else { continue };
        let pot_body = &body[j + 1..pot_c];
        if !pot_body.contains("selected_tab2") {
            return text.to_string();
        }
        log!("responsive_ui: ProvinceViewExtension.txt enabled always-visible province_tab1 overview for {}x{} ultrawide", vp.logical_w, vp.logical_h);
        return apply_byte_edits(text, vec![(win_o + 1 + j + 1, win_o + 1 + pot_c, " always = yes ".to_string())]);
    }
    text.to_string()
}

/// Expands MT3's `provinceview.gui` into a side-by-side ultrawide multi-column
/// dashboard on displays with `logical_w >= 1920 && logical_h >= 1000`:
/// Column 1 holds Overview (`province_tab1`), Column 2 holds the active MT3
/// detail tab (`tab2..tab11`) aligned flush with Column 1's bottom border, and
/// Column 3 drawers (`buildings_window` + PopDisplay, `institutions_window`,
/// etc.) dock dynamically beside Column 1 or Column 2 at runtime.
fn transform_provinceview_gui(text: &str, vp: Viewport) -> String {
    if vp.logical_w < PROVINCE_MULTICOL_MIN_W || vp.logical_h < PROVINCE_MULTICOL_MIN_H {
        return text.to_string();
    }
    let Some((pw_o, pw_c)) = find_named_block(text, "windowType", "province_window") else {
        return text.to_string();
    };
    let pw_body = &text[pw_o + 1..pw_c];
    let pw_base = pw_o + 1;
    // MT3 guard: require both `province_tab1` and `provinceview_tab2_population`.
    if find_named_block(pw_body, "windowType", "province_tab1").is_none()
        || find_named_block(pw_body, "windowType", "provinceview_tab2_population").is_none()
    {
        return text.to_string();
    }

    let mut edits = Vec::new();
    let mut tabs_moved = 0usize;
    // Place Column 2 at x = 552/554 so Column 1's 6 right-edge side-tab buttons
    // (x = 494..546) remain 100% uncovered and clickable while Column 2 is open.
    for (tab_name, new_x, new_y) in [
        ("provinceview_tab2_population", 552, 37),
        ("provinceview_tab3_industry", 554, 37),
        ("provinceview_tab4_state", 554, 37),
        ("provinceview_tab5_military", 554, 44),
        ("provinceview_tab6_infrastructure", 554, 37),
        ("provinceview_tab11_trade", 554, 37),
    ] {
        if let Some((to, tc)) = find_named_block(pw_body, "windowType", tab_name) {
            let tb = &pw_body[to + 1..tc];
            let base = pw_base + to + 1;
            let x_ok = push_xy_x_edit(tb, base, "position", new_x, &mut edits);
            let y_ok = push_xy_y_edit(tb, base, "position", new_y, &mut edits);
            if x_ok || y_ok {
                tabs_moved += 1;
            }
        }
    }

    let mut fields_refined = 0usize;

    // Center upper province modifier/buff strip strictly inside the gold frame
    // (`x = 26..492`, width `466`) with compact `25x25` icons (`35px` phys at
    // `gui_scale=1.40`) so buffs are symmetrically centered for any count and
    // `OverlappingElementsBoxType` auto-compresses cleanly beyond 18 icons.
    if let Some((pv_o, pv_c)) = find_named_block(text, "windowType", "provinceview") {
        let pv_body = &text[pv_o + 1..pv_c];
        if let Some((mo, mc)) = find_named_block(pv_body, "OverlappingElementsBoxType", "modifiers") {
            let mb = &pv_body[mo + 1..mc];
            let mbase = pv_o + 1 + mo + 1;
            if find_xy_pair(mb, "position").is_some_and(|(_, _, x, _)| x == 25) && find_xy_pair(mb, "size").is_some_and(|(_, _, x, _)| x == 470) {
                push_xy_x_edit(mb, mbase, "position", 26, &mut edits);
                push_xy_y_edit(mb, mbase, "position", -159, &mut edits);
                push_xy_x_edit(mb, mbase, "size", 466, &mut edits);
                push_ident_prop_edit(mb, mbase, "format", "center", &mut edits);
                push_int_prop_edit(mb, mbase, "spacing", 1, &mut edits);
                fields_refined += 1;
            }
        }
    }
    if let Some((mi_o, mi_c)) = find_named_block(text, "windowType", "province_modifier_item") {
        let mi_body = &text[mi_o + 1..mi_c];
        let mi_base = mi_o + 1;
        if find_xy_pair(mi_body, "size").is_some_and(|(_, _, x, y)| x == 32 && y == 32) {
            push_xy_x_edit(mi_body, mi_base, "size", 25, &mut edits);
            push_xy_y_edit(mi_body, mi_base, "size", 25, &mut edits);
            if let Some((o, c)) = find_named_block(mi_body, "iconType", "prov_modifier_bg") {
                push_float_prop_edit(&mi_body[o + 1..c], mi_base + o + 1, "scale", "0.85", &mut edits);
            }
            if let Some((o, c)) = find_named_block(mi_body, "iconType", "icon") {
                let ib = &mi_body[o + 1..c];
                push_xy_x_edit(ib, mi_base + o + 1, "position", -1, &mut edits);
                push_float_prop_edit(ib, mi_base + o + 1, "scale", "0.43", &mut edits);
            }
            fields_refined += 1;
        }
    }

    // Align all 4 columns of `province_tab1_pop` to uniform `format = right`,
    // `maxWidth = 88` (prevents `2173.500 %` ellipsis and fixes Col 2 misalignment).
    if let Some((pop_o, pop_c)) = find_named_block(pw_body, "windowType", "province_tab1_pop") {
        let pop_body = &pw_body[pop_o + 1..pop_c];
        let pop_base = pw_base + pop_o + 1;
        for (prefix, new_x) in [
            ("province_tab1_pop1_", 16),
            ("province_tab1_pop2_", 102),
            ("province_tab1_pop3_", 190),
            ("province_tab1_poptot_", 276),
        ] {
            for suffix in ["a", "b", "c", "d"] {
                let name = format!("{prefix}{suffix}");
                if let Some((o, c)) = find_named_block(pop_body, "instantTextBoxType", &name) {
                    let b = &pop_body[o + 1..c];
                    let base = pop_base + o + 1;
                    push_xy_x_edit(b, base, "position", new_x, &mut edits);
                    push_int_prop_edit(b, base, "maxWidth", 88, &mut edits);
                    push_ident_prop_edit(b, base, "format", "right", &mut edits);
                    fields_refined += 1;
                }
            }
        }
    }

    // Widen cramped boxes in `province_tab1_pol`:
    // - 3 left politics value boxes (`60 -> 76px`, center preserved at `82`),
    // - 4 estate loyalty+power rows `province_tab1_pol5_1..4` (`120 -> 142px`,
    //   eliminating `52.34%` -> `5 ...` truncation).
    if let Some((pol_o, pol_c)) = find_named_block(pw_body, "windowType", "province_tab1_pol") {
        let pol_body = &pw_body[pol_o + 1..pol_c];
        let pol_base = pw_base + pol_o + 1;
        for name in ["province_tab1_pol1_b", "province_tab1_pol3_b", "province_tab1_pol4_b"] {
            if let Some((o, c)) = find_named_block(pol_body, "instantTextBoxType", name) {
                let b = &pol_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == 52) && extract_int_in_block(b, "maxWidth") == Some(60) {
                    push_xy_x_edit(b, pol_base + o + 1, "position", 44, &mut edits);
                    push_int_prop_edit(b, pol_base + o + 1, "maxWidth", 76, &mut edits);
                    fields_refined += 1;
                }
            }
        }
        for name in ["province_tab1_pol5_1", "province_tab1_pol5_2", "province_tab1_pol5_3", "province_tab1_pol5_4"] {
            if let Some((o, c)) = find_named_block(pol_body, "instantTextBoxType", name) {
                let b = &pol_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == 132) && extract_int_in_block(b, "maxWidth") == Some(120) {
                    push_xy_x_edit(b, pol_base + o + 1, "position", 129, &mut edits);
                    push_int_prop_edit(b, pol_base + o + 1, "maxWidth", 142, &mut edits);
                    fields_refined += 1;
                }
            }
        }
    }

    // Vertically center `province_tab1_culture` (`95 -> 91`) and `religion`
    // (`326 -> 323`) inside their 20px dark frames so Chinese glyphs never touch
    // the bottom border.
    if let Some((o, c)) = find_named_block(pw_body, "instantTextBoxType", "province_tab1_culture") {
        let b = &pw_body[o + 1..c];
        if find_xy_pair(b, "position").is_some_and(|(_, _, x, y)| x == 377 && y == 95) {
            push_xy_y_edit(b, pw_base + o + 1, "position", 91, &mut edits);
            fields_refined += 1;
        }
    }
    if let Some((o, c)) = find_named_block(pw_body, "instantTextBoxType", "religion") {
        let b = &pw_body[o + 1..c];
        if find_xy_pair(b, "position").is_some_and(|(_, _, x, y)| x == 384 && y == 326) {
            push_xy_y_edit(b, pw_base + o + 1, "position", 323, &mut edits);
            fields_refined += 1;
        }
    }

    // Nudge the 7 left-side resource/industry icons in `province_tab1_eco` left by
    // 4-5px, align both total boxes cleanly in `52..175` (vertically centered in
    // their recessed frames), and center/widen the 4 tax rows (`145 -> 154px`).
    if let Some((eco_o, eco_c)) = find_named_block(pw_body, "windowType", "province_tab1_eco") {
        let eco_body = &pw_body[eco_o + 1..eco_c];
        let eco_base = pw_base + eco_o + 1;
        for (name, old_x, new_x) in [
            ("province_tab1_farmland", 22, 18),
            ("province_tab1_forestry", 22, 18),
            ("province_tab1_mines", 40, 35),
            ("province_tab1_fishery", 40, 35),
            ("province_tab1_industrial", 30, 26),
            ("province_tab1_knowledge", 22, 18),
            ("province_tab1_commerce", 38, 34),
        ] {
            if let Some((o, c)) = find_named_block(eco_body, "guiButtonType", name) {
                let b = &eco_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == old_x) {
                    push_xy_x_edit(b, eco_base + o + 1, "position", new_x, &mut edits);
                    fields_refined += 1;
                }
            }
        }
        for (name, old_x, old_y, new_y) in [
            ("province_tab1_eco_total_resource", 44, 37, 35),
            ("province_tab1_eco_total_industry", 48, 77, 76),
        ] {
            if let Some((o, c)) = find_named_block(eco_body, "instantTextBoxType", name) {
                let b = &eco_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, y)| x == old_x && y == old_y) && extract_int_in_block(b, "maxWidth") == Some(140) {
                    push_xy_x_edit(b, eco_base + o + 1, "position", 52, &mut edits);
                    push_xy_y_edit(b, eco_base + o + 1, "position", new_y, &mut edits);
                    push_int_prop_edit(b, eco_base + o + 1, "maxWidth", 123, &mut edits);
                    fields_refined += 1;
                }
            }
        }
        for (name, old_y, new_y) in [
            ("province_tab1_eco8", 36, 35),
            ("province_tab1_eco9", 56, 55),
            ("province_tab1_eco11", 76, 75),
            ("province_tab1_eco10", 96, 95),
        ] {
            if let Some((o, c)) = find_named_block(eco_body, "instantTextBoxType", name) {
                let b = &eco_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, y)| x == 180 && y == old_y) && extract_int_in_block(b, "maxWidth") == Some(145) {
                    push_xy_x_edit(b, eco_base + o + 1, "position", 179, &mut edits);
                    push_xy_y_edit(b, eco_base + o + 1, "position", new_y, &mut edits);
                    push_int_prop_edit(b, eco_base + o + 1, "maxWidth", 154, &mut edits);
                    fields_refined += 1;
                }
            }
        }
    }

    // Widen `province_tab1_mil` (`潜在值` / `目标额` `140 -> 160px`, flush at `x = 28`)
    // plus `manpower_value` / `sailor_value` (`64 -> 78px`, right edge `164` aligned
    // flush with `目标额` / `潜在值` values).
    if let Some((mil_o, mil_c)) = find_named_block(pw_body, "windowType", "province_tab1_mil") {
        let mil_body = &pw_body[mil_o + 1..mil_c];
        let mil_base = pw_base + mil_o + 1;
        for name in ["province_tab1_mil1", "province_tab1_mil2"] {
            if let Some((o, c)) = find_named_block(mil_body, "instantTextBoxType", name) {
                let b = &mil_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == 29) && extract_int_in_block(b, "maxWidth") == Some(140) {
                    push_xy_x_edit(b, mil_base + o + 1, "position", 28, &mut edits);
                    push_int_prop_edit(b, mil_base + o + 1, "maxWidth", 160, &mut edits);
                    fields_refined += 1;
                }
            }
        }
    }
    for name in ["manpower_value", "sailor_value"] {
        if let Some((o, c)) = find_named_block(pw_body, "instantTextBoxType", name) {
            let b = &pw_body[o + 1..c];
            if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == 102) && extract_int_in_block(b, "maxWidth") == Some(64) {
                push_xy_x_edit(b, pw_base + o + 1, "position", 86, &mut edits);
                push_int_prop_edit(b, pw_base + o + 1, "maxWidth", 78, &mut edits);
                fields_refined += 1;
            }
        }
    }

    // Align Population detail tab (`provinceview_tab2_population`):
    // 1. Widen the upper 6 pop stat columns (`75 -> 78px`) against `...` truncation.
    // 2. Align the 6 bottom-row labor/balance cells (`tab2_*_labor_1`) right-flush
    //    with the upper 6 columns (clear of the wave icon on the left).
    // 3. Fix `tab2_income`'s 6 columns from overflowing `left, maxWidth=100` to
    //    cell-exact `right, maxWidth=72` matching `tab2_income_bg.dds` dividers.
    // 4. Widen all 70px cells in `tab2_food_life`/`tab2_comfort`/`tab2_luxury` -> 76px.
    if let Some((t2_o, t2_c)) = find_named_block(pw_body, "windowType", "provinceview_tab2_population") {
        let t2_body = &pw_body[t2_o + 1..t2_c];
        let t2_base = pw_base + t2_o + 1;
        for (name, new_x) in [
            ("tab2_sf_1", 12),
            ("tab2_nm_1", 90),
            ("tab2_re_1", 169),
            ("tab2_bg_1", 247),
            ("tab2_no_1", 325),
            ("tab2_cl_1", 403),
        ] {
            if let Some((o, c)) = find_named_block(t2_body, "instantTextBoxType", name) {
                let b = &t2_body[o + 1..c];
                if extract_int_in_block(b, "maxWidth") == Some(75) {
                    push_xy_x_edit(b, t2_base + o + 1, "position", new_x, &mut edits);
                    push_int_prop_edit(b, t2_base + o + 1, "maxWidth", 78, &mut edits);
                    fields_refined += 1;
                }
            }
        }
        for (name, new_x) in [
            ("tab2_sf_labor_1", 36),
            ("tab2_nm_labor_1", 114),
            ("tab2_re_labor_1", 193),
            ("tab2_bg_labor_1", 271),
            ("tab2_no_labor_1", 349),
            ("tab2_cl_labor_1", 427),
        ] {
            if let Some((o, c)) = find_named_block(t2_body, "instantTextBoxType", name) {
                let b = &t2_body[o + 1..c];
                let base = t2_base + o + 1;
                push_xy_x_edit(b, base, "position", new_x, &mut edits);
                push_int_prop_edit(b, base, "maxWidth", 54, &mut edits);
                push_ident_prop_edit(b, base, "format", "right", &mut edits);
                fields_refined += 1;
            }
        }
        if let Some((inc_o, inc_c)) = find_named_block(t2_body, "windowType", "tab2_income") {
            let inc_body = &t2_body[inc_o + 1..inc_c];
            let inc_base = t2_base + inc_o + 1;
            for (name, new_x) in [
                ("tab2_icome_sf", 45),
                ("tab2_icome_nm", 119),
                ("tab2_icome_re", 193),
                ("tab2_icome_bg", 267),
                ("tab2_icome_no", 341),
                ("tab2_icome_cl", 415),
            ] {
                if let Some((o, c)) = find_named_block(inc_body, "instantTextBoxType", name) {
                    let b = &inc_body[o + 1..c];
                    let base = inc_base + o + 1;
                    push_xy_x_edit(b, base, "position", new_x, &mut edits);
                    push_int_prop_edit(b, base, "maxWidth", 72, &mut edits);
                    push_ident_prop_edit(b, base, "format", "right", &mut edits);
                    fields_refined += 1;
                }
            }
        }
        for sub_name in ["tab2_food_life", "tab2_comfort", "tab2_luxury"] {
            if let Some((so, sc)) = find_named_block(t2_body, "windowType", sub_name) {
                fields_refined += widen_matching_textboxes(&t2_body[so + 1..sc], t2_base + so + 1, 70, 76, -3, &mut edits);
            }
        }
    }

    // Widen `provinceview_tab3_industry` property columns (`65 -> 73px`) and all
    // 16 industry cards' numeric cells (`58 -> 72px`) to eliminate `...` clipping.
    if let Some((t3_o, t3_c)) = find_named_block(pw_body, "windowType", "provinceview_tab3_industry") {
        let t3_body = &pw_body[t3_o + 1..t3_c];
        let t3_base = pw_base + t3_o + 1;
        fields_refined += widen_matching_textboxes(t3_body, t3_base, 65, 73, -4, &mut edits);
        for slot in 0..16 {
            let win_name = format!("provinceview_tab3_{slot}_window");
            if let Some((so, sc)) = find_named_block(t3_body, "windowType", &win_name) {
                let sb = &t3_body[so + 1..sc];
                let sbase = t3_base + so + 1;
                for (suffix, shift_x) in [("text_1", 0), ("text_2", -13), ("text_3", 0), ("text_4", -13)] {
                    let tb_name = format!("provinceview_tab3_{slot}_{suffix}");
                    if let Some((o, c)) = find_named_block(sb, "instantTextBoxType", &tb_name) {
                        let b = &sb[o + 1..c];
                        if extract_int_in_block(b, "maxWidth") == Some(58) {
                            if shift_x != 0 {
                                if let Some((_, _, x, _)) = find_xy_pair(b, "position") {
                                    push_xy_x_edit(b, sbase + o + 1, "position", x + shift_x, &mut edits);
                                }
                            }
                            push_int_prop_edit(b, sbase + o + 1, "maxWidth", 72, &mut edits);
                            fields_refined += 1;
                        }
                    }
                }
            }
        }
    }

    // Widen `provinceview_tab4_state` estate boxes (145 -> 153px) to prevent
    // Chinese tax line wrapping and `"..."` truncation.
    if let Some((t4_o, t4_c)) = find_named_block(pw_body, "windowType", "provinceview_tab4_state") {
        let t4_body = &pw_body[t4_o + 1..t4_c];
        let t4_base = pw_base + t4_o + 1;
        for (name, old_x, new_x) in [
            ("provinceview_tab4_state_peasants", 22, 19),
            ("provinceview_tab4_state_nomads", 180, 177),
            ("provinceview_tab4_state_residents", 180, 177),
            ("provinceview_tab4_state_bureaucracy", 338, 335),
            ("provinceview_tab4_state_nobles", 22, 19),
            ("provinceview_tab4_state_clergy", 180, 177),
            ("provinceview_tab4_state_burghers", 338, 335),
        ] {
            if let Some((o, c)) = find_named_block(t4_body, "instantTextBoxType", name) {
                let b = &t4_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == old_x) && extract_int_in_block(b, "maxWidth") == Some(145) {
                    push_xy_x_edit(b, t4_base + o + 1, "position", new_x, &mut edits);
                    push_int_prop_edit(b, t4_base + o + 1, "maxWidth", 153, &mut edits);
                    fields_refined += 1;
                }
            }
        }
    }

    // Widen `provinceview_tab5_military` middle manpower column (143 -> 150px)
    // and bottom-left naval manpower box (140 -> 220px).
    if let Some((t5_o, t5_c)) = find_named_block(pw_body, "windowType", "provinceview_tab5_military") {
        let t5_body = &pw_body[t5_o + 1..t5_c];
        let t5_base = pw_base + t5_o + 1;
        for name in [
            "provinceview_tab5_military_na_2",
            "provinceview_tab5_military_nl_2",
            "provinceview_tab5_military_cm_2",
            "provinceview_tab5_military_ch_2",
        ] {
            if let Some((o, c)) = find_named_block(t5_body, "instantTextBoxType", name) {
                let b = &t5_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == 186) && extract_int_in_block(b, "maxWidth") == Some(143) {
                    push_xy_x_edit(b, t5_base + o + 1, "position", 184, &mut edits);
                    push_int_prop_edit(b, t5_base + o + 1, "maxWidth", 150, &mut edits);
                    fields_refined += 1;
                }
            }
        }
        if let Some((o, c)) = find_named_block(t5_body, "instantTextBoxType", "provinceview_tab5_military_navy") {
            let b = &t5_body[o + 1..c];
            if extract_int_in_block(b, "maxWidth") == Some(140) {
                push_int_prop_edit(b, t5_base + o + 1, "maxWidth", 220, &mut edits);
                fields_refined += 1;
            }
        }
    }

    // Widen `provinceview_tab11_trade` bought/sold quantity columns (53 -> 68px).
    if let Some((t11_o, t11_c)) = find_named_block(pw_body, "windowType", "provinceview_tab11_trade") {
        let t11_body = &pw_body[t11_o + 1..t11_c];
        let t11_base = pw_base + t11_o + 1;
        for (name, old_x, new_x, old_w, new_w) in [
            ("provinceview_tab11_bought", 29, 29, 152, 136),
            ("provinceview_tab11_bought_q", 183, 168, 53, 68),
            ("provinceview_tab11_sold", 266, 266, 152, 136),
            ("provinceview_tab11_sold_q", 420, 405, 53, 68),
        ] {
            if let Some((o, c)) = find_named_block(t11_body, "instantTextBoxType", name) {
                let b = &t11_body[o + 1..c];
                if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == old_x) && extract_int_in_block(b, "maxWidth") == Some(old_w) {
                    if new_x != old_x {
                        push_xy_x_edit(b, t11_base + o + 1, "position", new_x, &mut edits);
                    }
                    push_int_prop_edit(b, t11_base + o + 1, "maxWidth", new_w, &mut edits);
                    fields_refined += 1;
                }
            }
        }
    }

    // Restore hardcoded Chinese labels in PopDisplay's `provinceview.gui` when
    // running on a Chinese MT3 playset (detected by existing MT3-CN legacy
    // `\x10` escapes already present in the file, so English playsets stay untouched).
    if text.contains('\x10') {
        for (kind, name, prop, expected, replacement) in [
            ("instantTextBoxType", "nvlmat", "text", "Naval Mat.", "海军物资"),
            ("guiButtonType", "button_diploaction", "buttonText", "_         Diplomacy", "_         外交"),
            ("instantTextBoxType", "cost_label_type", "text", "Cost", "花费"),
            ("instantTextBoxType", "trauma_text", "text", "Trauma", "荒废度"),
            ("instantTextBoxType", "all_present", "text", "All institutions present", "所有思潮均已出现"),
        ] {
            if let Some((o, c)) = find_named_block(text, kind, name) {
                if push_quoted_prop_edit(&text[o + 1..c], o + 1, prop, expected, replacement, &mut edits) {
                    fields_refined += 1;
                }
            }
        }
    }

    if tabs_moved > 0 {
        PROVINCE_MULTICOL_ACTIVE.store(true, Ordering::Release);
        log!(
            "responsive_ui: provinceview.gui enabled ultrawide multi-column dashboard for {}x{}: {} detail tab(s) -> Column 2, {} field(s) aligned/widened",
            vp.logical_w,
            vp.logical_h,
            tabs_moved,
            fields_refined
        );
    }
    apply_byte_edits(text, edits)
}

/// Widens every `instantTextBoxType` inside `scope` whose `maxWidth == old_w`
/// to `new_w` and shifts its `position.x` by `shift_x`.
fn widen_matching_textboxes(scope: &str, base_offset: usize, old_w: i32, new_w: i32, shift_x: i32, edits: &mut Vec<(usize, usize, String)>) -> usize {
    let lower = scope.to_ascii_lowercase();
    let needle = "instanttextboxtype";
    let bytes = lower.as_bytes();
    let mut off = 0usize;
    let mut count = 0usize;
    while let Some(pos) = lower[off..].find(needle) {
        let abs = off + pos;
        off = abs + needle.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if !prev_ok || is_in_line_comment(scope, abs) {
            continue;
        }
        let mut j = off;
        while j < scope.len() && scope.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= scope.len() || scope.as_bytes()[j] != b'=' {
            continue;
        }
        j += 1;
        while j < scope.len() && scope.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= scope.len() || scope.as_bytes()[j] != b'{' {
            continue;
        }
        let Some(close) = find_matching_brace(scope, j) else { continue };
        let body = &scope[j + 1..close];
        if extract_int_in_block(body, "maxWidth") == Some(old_w) {
            if shift_x != 0 {
                if let Some((_, _, x, _)) = find_xy_pair(body, "position") {
                    push_xy_x_edit(body, base_offset + j + 1, "position", x + shift_x, edits);
                }
            }
            push_int_prop_edit(body, base_offset + j + 1, "maxWidth", new_w, edits);
            count += 1;
        }
        off = close + 1;
    }
    count
}

fn scale_xy_prop(body: &str, base: usize, prop: &str, scale: f32, edits: &mut Vec<(usize, usize, String)>) {
    if let Some((_, _, x, y)) = find_xy_pair(body, prop) {
        let nx = (x as f32 * scale).round() as i32;
        let ny = (y as f32 * scale).round() as i32;
        if nx != x {
            push_xy_x_edit(body, base, prop, nx, edits);
        }
        if ny != y {
            push_xy_y_edit(body, base, prop, ny, edits);
        }
    }
}

/// Recursively scales every widget (`windowType`, `iconType`, `guiButtonType`,
/// `instantTextBoxType`) inside a pure-custom MT3 window such as `mtui_atlas_window`,
/// giving every text box +4px/+2px safety headroom so Chinese labels never clip.
fn scale_atlas_subtree(text: &str, open: usize, close: usize, scale: f32, edits: &mut Vec<(usize, usize, String)>) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = open + 1;
    let mut scaled = 0usize;
    while i < close {
        let b = bytes[i];
        if b == b'#' && !in_str {
            while i < close && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str {
            if b == b'{' {
                depth += 1;
                i += 1;
                continue;
            }
            if b == b'}' {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if depth == 0 && (b.is_ascii_alphabetic() || b == b'_') {
                let start = i;
                while i < close && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let kind = &text[start..i];
                let is_win = kind.eq_ignore_ascii_case("windowType");
                let is_sprite = kind.eq_ignore_ascii_case("iconType") || kind.eq_ignore_ascii_case("guiButtonType");
                let is_tb = kind.eq_ignore_ascii_case("instantTextBoxType");
                if is_win || is_sprite || is_tb {
                    let mut j = i;
                    while j < close && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < close && bytes[j] == b'=' {
                        j += 1;
                        while j < close && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j < close && bytes[j] == b'{' {
                            if let Some(wc) = find_matching_brace(text, j) {
                                let body = &text[j + 1..wc];
                                let base = j + 1;
                                if is_win {
                                    // Scale only direct window properties before descending into children.
                                    scale_direct_window_xy(body, base, scale, edits);
                                    scaled += 1 + scale_atlas_subtree(text, j, wc, scale, edits);
                                } else if is_sprite {
                                    if extract_quoted_value(body, "name").is_some_and(|(_, _, n)| n.eq_ignore_ascii_case("mtui_atlas_bg")) {
                                        // EU4 ignores `scale` on a `windowType`'s `backGround` button.
                                        // Swap `mtui_atlas_bg` to a tiled transparent hit/drag surface
                                        // and draw `GFX_mtui_atlas_bg` via a scaled `iconType` right after it.
                                        let bg_btn = concat!(
                                            "guiButtonType = { name = \"mtui_atlas_bg\" quadTextureSprite = \"GFX_event_bg_transparency\" ",
                                            "position = { x = 0 y = 0 } Orientation = \"UPPER_LEFT\" }",
                                        );
                                        let bg_head = concat!(
                                            "iconType = { name = \"mtui_atlas_bg_scaled\" spriteType = \"GFX_mtui_atlas_bg\" ",
                                            "position = { x = 0 y = 0 } Orientation = \"UPPER_LEFT\" scale = ",
                                        );
                                        edits.push((start, wc + 1, format!("{bg_btn}\n\t\t\t\t{bg_head}{scale:.3} alwaystransparent = yes }}")));
                                    } else {
                                        scale_xy_prop(body, base, "position", scale, edits);
                                        scale_xy_prop(body, base, "size", scale, edits);
                                        if let Some((s, e, cur_scale)) = find_float_span_in_block(body, "scale") {
                                            edits.push((base + s, base + e, format!("{:.3}", cur_scale * scale)));
                                        } else {
                                            edits.push((wc, wc, format!(" scale = {scale:.3} ")));
                                        }
                                    }
                                    scaled += 1;
                                } else {
                                    // Preserve exact horizontal alignment when adding +4px safety
                                    // headroom to `maxWidth` (`centre` -> -2px, `right` -> -4px),
                                    // and center Atlas tax pill values over their `x=496` gold pills.
                                    let is_tax_val = extract_quoted_value(body, "name")
                                        .is_some_and(|(_, _, n)| matches!(n.as_str(), "mtui_at_b_tx_adm_v" | "mtui_at_b_tx_dip_v" | "mtui_at_b_tx_mil_v"));
                                    let fmt = extract_ident_in_block(body, "format");
                                    let x_adj = match fmt {
                                        Some(f) if f.eq_ignore_ascii_case("centre") || f.eq_ignore_ascii_case("center") => -2,
                                        Some(f) if f.eq_ignore_ascii_case("right") => -4,
                                        _ => 0,
                                    };
                                    if let Some((_, _, x, y)) = find_xy_pair(body, "position") {
                                        let base_x = if is_tax_val && x == 500 { 496 } else { x };
                                        let nx = (base_x as f32 * scale).round() as i32 + x_adj;
                                        let ny = (y as f32 * scale).round() as i32;
                                        if nx != x {
                                            push_xy_x_edit(body, base, "position", nx, edits);
                                        }
                                        if ny != y {
                                            push_xy_y_edit(body, base, "position", ny, edits);
                                        }
                                    }
                                    if let Some(mw) = extract_int_in_block(body, "maxWidth") {
                                        let nw = (mw as f32 * scale).round() as i32 + 4;
                                        push_int_prop_edit(body, base, "maxWidth", nw, edits);
                                    }
                                    if let Some(mh) = extract_int_in_block(body, "maxHeight") {
                                        let nh = (mh as f32 * scale).round() as i32 + 2;
                                        push_int_prop_edit(body, base, "maxHeight", nh, edits);
                                    }
                                    scaled += 1;
                                }
                                i = wc + 1;
                                continue;
                            }
                        }
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    scaled
}

/// Scales top-level (depth-0) `position` and `size` properties of a `windowType`
/// without touching nested child widgets.
fn scale_direct_window_xy(body: &str, base: usize, scale: f32, edits: &mut Vec<(usize, usize, String)>) {
    let bytes = body.as_bytes();
    let n = bytes.len();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'#' && !in_str {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str {
            if b == b'{' {
                depth += 1;
                i += 1;
                continue;
            }
            if b == b'}' {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if depth == 0 && (b.is_ascii_alphabetic() || b == b'_') {
                let start = i;
                while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let key = &body[start..i];
                if key.eq_ignore_ascii_case("position") || key.eq_ignore_ascii_case("size") {
                    let mut j = i;
                    while j < n && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < n && bytes[j] == b'=' {
                        j += 1;
                        while j < n && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j < n && bytes[j] == b'{' {
                            if let Some(close) = find_matching_brace(body, j) {
                                let inner = &body[j + 1..close];
                                if let Some((xs, xe, x)) = find_int_span_in_block(inner, "x") {
                                    let nx = (x as f32 * scale).round() as i32;
                                    edits.push((base + j + 1 + xs, base + j + 1 + xe, nx.to_string()));
                                }
                                if let Some((ys, ye, y)) = find_int_span_in_block(inner, "y") {
                                    let ny = (y as f32 * scale).round() as i32;
                                    edits.push((base + j + 1 + ys, base + j + 1 + ye, ny.to_string()));
                                }
                                i = close + 1;
                                continue;
                            }
                        }
                    }
                }
                continue;
            }
        }
        i += 1;
    }
}

/// Widens cramped numeric slots in MT3/PopDisplay's topbar (`topbar.gui`) so
/// 4-digit monarch power (`3522`), 6-char sailors (`14,054`), envoy counts (`0/8`),
/// and PopDisplay population/wealth/estate percentages never overlap their icons.
fn push_topbar_numeric_edits(prefix: &str, edits: &mut Vec<(usize, usize, String)>) -> usize {
    let mut n = 0usize;
    // Lift envoy counts 4px (`77 -> 73`) squarely inside the red ribbon and clear
    // of the topbar bottom gold frame border.
    for name in ["text_merchants", "text_settlers", "text_diplomats", "text_missionaries"] {
        if let Some((o, c)) = find_named_block(prefix, "instantTextBoxType", name) {
            let b = &prefix[o + 1..c];
            if find_xy_pair(b, "position").is_some_and(|(_, _, _, y)| y == 77) {
                push_xy_y_edit(b, o + 1, "position", 73, edits);
                n += 1;
            }
        }
    }
    // Nudge monarch-power, manpower, and sailors icons slightly left for room.
    // Shrink the manpower icon (`scale 0.952 -> 0.78`, `x=550, y=44`) so 6-char
    // manpower values like `96,238` never get occluded by the rightmost soldier.
    // Keep estate icons at their exact original X so they stay clear of dividers.
    for (kind, name, old_x, new_x) in [
        ("iconType", "icon_ADM", 374, 370),
        ("iconType", "icon_DIP", 375, 371),
        ("iconType", "icon_MIL", 375, 371),
        ("iconType", "icon_sailors", 557, 550),
        ("guiButtonType", "mtui_tb_icon_sailors_click", 557, 550),
    ] {
        if let Some((o, c)) = find_named_block(prefix, kind, name) {
            let b = &prefix[o + 1..c];
            if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == old_x) {
                push_xy_x_edit(b, o + 1, "position", new_x, edits);
                n += 1;
            }
        }
    }
    for (kind, name) in [("iconType", "icon_manpower"), ("guiButtonType", "mtui_tb_icon_manpower_click")] {
        if let Some((o, c)) = find_named_block(prefix, kind, name) {
            let b = &prefix[o + 1..c];
            if find_xy_pair(b, "position").is_some_and(|(_, _, x, y)| x == 554 && y == 42) {
                push_xy_x_edit(b, o + 1, "position", 550, edits);
                push_xy_y_edit(b, o + 1, "position", 44, edits);
                push_float_prop_edit(b, o + 1, "scale", "0.78", edits);
                n += 1;
            }
        }
    }
    // Widen right-aligned numeric boxes purely leftward (keeping right edges inside
    // each column's recessed border so text never collides with gold dividers).
    for (name, old_x, new_x, old_w, new_w) in [
        ("text_ADM", 403, 396, 34, 44),
        ("text_DIP", 403, 396, 34, 44),
        ("text_MIL", 403, 396, 34, 44),
        ("text_gold", 477, 471, 47, 53),
        ("mtui_tb_income", 477, 471, 47, 53),
        ("mtui_tb_expense", 477, 471, 47, 53),
        ("mtui_tb_milbudget", 581, 578, 45, 50),
        ("text_manpower", 581, 569, 45, 59),
        ("text_sailors", 581, 573, 45, 55),
        ("mtui_tb_pop", 1015, 1010, 58, 64),
        ("mtui_tb_growth", 1015, 1010, 58, 64),
        ("mtui_tb_wealth", 1015, 1010, 58, 64),
        ("mtui_tb_no_loy", 1105, 1098, 38, 44),
        ("mtui_tb_no_pow", 1105, 1098, 38, 44),
        ("mtui_tb_bg_loy", 1169, 1162, 38, 44),
        ("mtui_tb_bg_pow", 1169, 1162, 38, 44),
        ("mtui_tb_cl_loy", 1233, 1226, 38, 44),
        ("mtui_tb_cl_pow", 1233, 1226, 38, 44),
        ("mtui_tb_tr_loy", 1297, 1290, 38, 44),
        ("mtui_tb_tr_pow", 1297, 1290, 38, 44),
    ] {
        if let Some((o, c)) = find_named_block(prefix, "instantTextBoxType", name) {
            let b = &prefix[o + 1..c];
            if find_xy_pair(b, "position").is_some_and(|(_, _, x, _)| x == old_x) && extract_int_in_block(b, "maxWidth") == Some(old_w) {
                push_xy_x_edit(b, o + 1, "position", new_x, edits);
                push_int_prop_edit(b, o + 1, "maxWidth", new_w, edits);
                n += 1;
            }
        }
    }
    n
}

/// Scales MT3's National Atlas (`mtui_atlas_window`, `1056×727`) up cleanly on
/// large displays (fixing clipped Chinese text inside tight `fixedsize` boxes),
/// widens cramped MT3/PopDisplay topbar numeric slots, and keeps Atlas below
/// the topbar on shorter viewports.
fn transform_topbar_atlas(text: &str, vp: Viewport, expand_panels: bool) -> String {
    let mut edits = Vec::new();
    let atlas_span = find_named_block(text, "windowType", "mtui_atlas_window");
    let tb_prefix = match atlas_span {
        Some((win_o, _)) => &text[..win_o],
        None => text,
    };
    let tb_edits = if expand_panels { push_topbar_numeric_edits(tb_prefix, &mut edits) } else { 0 };

    if let Some((win_o, win_c)) = atlas_span {
        let win_body = &text[win_o + 1..win_c];
        if expand_panels && vp.logical_w >= PROVINCE_MULTICOL_MIN_W && vp.logical_h >= PROVINCE_MULTICOL_MIN_H {
            let scale = ((vp.logical_h - 130) as f32 / 727.0).clamp(1.18, 1.32);
            let new_w = (1056.0 * scale).round() as i32;
            let new_h = (727.0 * scale).round() as i32;
            let pos_x = -new_w / 2;
            let pos_y = (-new_h / 2).max(106 - vp.logical_h / 2);

            push_xy_x_edit(win_body, win_o + 1, "position", pos_x, &mut edits);
            push_xy_y_edit(win_body, win_o + 1, "position", pos_y, &mut edits);
            push_xy_x_edit(win_body, win_o + 1, "size", new_w, &mut edits);
            push_xy_y_edit(win_body, win_o + 1, "size", new_h, &mut edits);
            let widgets = scale_atlas_subtree(text, win_o, win_c, scale, &mut edits);
            log!(
                "responsive_ui: topbar.gui widened {tb_edits} slot(s), Atlas {scale:.2}x ({new_w}x{new_h}, {widgets} widgets) for {}x{}",
                vp.logical_w,
                vp.logical_h
            );
            return apply_byte_edits(text, edits);
        }

        // Compact screens: at CENTER orientation, top edge is `logical_h / 2 + pos_y`.
        // Keep top edge >= 112 when screen is shorter than 952 logical units.
        let min_pos_y = 112 - vp.logical_h / 2;
        if min_pos_y > -364 && push_xy_y_edit(win_body, win_o + 1, "position", min_pos_y, &mut edits) {
            log!("responsive_ui: topbar.gui clamped mtui_atlas_window y -> {min_pos_y} for logical_h={}", vp.logical_h);
        }
    }
    if tb_edits > 0 {
        log!("responsive_ui: topbar.gui widened {tb_edits} cramped topbar numeric slot(s)");
    }
    apply_byte_edits(text, edits)
}

fn extract_ident_in_block<'a>(block_body: &'a str, prop: &str) -> Option<&'a str> {
    let lower = block_body.to_ascii_lowercase();
    let klower = prop.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut off = 0;
    while let Some(pos) = lower[off..].find(&klower) {
        let abs = off + pos;
        off = abs + klower.len();
        let prev_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let line_start = block_body[..abs].rfind('\n').map_or(0, |p| p + 1);
        if !prev_ok || block_body[line_start..abs].contains('#') {
            continue;
        }
        let mut j = off;
        while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < block_body.len() && block_body.as_bytes()[j] == b'=' {
            j += 1;
            while j < block_body.len() && block_body.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            let start = j;
            while j < block_body.len() && (block_body.as_bytes()[j].is_ascii_alphanumeric() || block_body.as_bytes()[j] == b'_') {
                j += 1;
            }
            if j > start {
                return Some(&block_body[start..j]);
            }
        }
    }
    None
}

/// Converts `textSpriteType` entries in `mtui_atlas_budget.gfx` to `spriteType`
/// when Atlas scaling is active. EU4 ignores `scale = ...` on `textSpriteType`,
/// leaving budget pills/buttons at 1× while their `spriteType` highlights,
/// checkmarks, and value overlays scale to `1.18×..1.32×`.
fn transform_atlas_budget_gfx(text: &str, vp: Viewport) -> String {
    if vp.logical_w < PROVINCE_MULTICOL_MIN_W || vp.logical_h < PROVINCE_MULTICOL_MIN_H {
        return text.to_string();
    }
    let count = text.matches("textSpriteType = {").count();
    if count == 0 {
        return text.to_string();
    }
    log!("responsive_ui: mtui_atlas_budget.gfx converted {count} textSpriteType(s) -> spriteType for scaled Atlas");
    text.replace("textSpriteType = {", "spriteType = {")
}

/// Widens MT3's `ToolTip` box in `core.gui` (`maxWidth = 580 -> 720`) so wide
/// 6-column population/trade/production tooltip tables never wrap Column 6.
fn transform_core_tooltip(text: &str) -> String {
    let Some((o, c)) = find_named_block(text, "textBoxType", "ToolTip") else {
        return text.to_string();
    };
    let body = &text[o + 1..c];
    if extract_int_in_block(body, "maxWidth") != Some(580) {
        return text.to_string();
    }
    let mut edits = Vec::new();
    push_int_prop_edit(body, o + 1, "maxWidth", 720, &mut edits);
    if !edits.is_empty() {
        log!("responsive_ui: core.gui widened ToolTip maxWidth 580 -> 720 for wide MT3 tables");
    }
    apply_byte_edits(text, edits)
}

/// Restores exact column alignment across Page 1 (`Disp_Pop0`), Page 2
/// (`Disp_Pop1`), and Page 4 (`Disp_Pop3`, labor supply/demand/balance) in
/// MT3-CN's `SYS-Disp_Pop_l_english.yml` under Harmony's TTF font metrics.
fn transform_disp_pop_loc(text: &str) -> String {
    if !text.contains('\x10') {
        return text.to_string();
    }
    const POP0_KEYS: &[&str] = &[
        "Disp_Pop0_PopTotal:",
        "Disp_Pop0_PopRatio:",
        "Disp_Pop0_PopBirth:",
        "Disp_Pop0_PopIn:",
        "Disp_Pop0_PopOut:",
        "Disp_Pop0_Promoted:",
        "Disp_Pop0_Demoted:",
    ];
    let mut out = String::with_capacity(text.len());
    let mut changed = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let trimmed = raw_line.trim_start();
        let line = if let Some(key) = POP0_KEYS.iter().copied().find(|k| trimmed.starts_with(k)) {
            let sep = if key == "Disp_Pop0_PopRatio:" { "   £3px£" } else { "  " };
            let mut fixed = normalize_bracket_gaps(raw_line, sep);
            if key == "Disp_Pop0_PopRatio:" {
                fixed = fixed.replace(":£10px£ ", ":£20px£ ");
            } else if key == "Disp_Pop0_PopBirth:" {
                fixed = fixed.replace("£4px£§Y", "£16px£§Y");
            } else if key != "Disp_Pop0_PopTotal:" {
                fixed = fixed.replace("£33px£§", "£40px£§");
            }
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop0_IdealSize:") {
            let fixed = raw_line.replace("                             £3px£", "£80px££21px£").replace("]  [", "]  £3px£[");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop0_FoodExpec:")
            || trimmed.starts_with("Disp_Pop0_LifeExpec:")
            || trimmed.starts_with("Disp_Pop0_ComfortExpec:")
            || trimmed.starts_with("Disp_Pop0_LuxuryExpec:")
            || trimmed.starts_with("Disp_Pop0_Knowledge:")
        {
            let fixed = raw_line.replace("%£3px£", "%£6px£");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop1_Header:") {
            let fixed = raw_line.replace("                            £mod_pop_SF£", "                 £mod_pop_SF£");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop1_EliteBG:") {
            let fixed = raw_line.replace("£80px££80px££80px££42px££23px£", "£80px££80px££80px££16px£");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop1_CorruptionInc:") {
            let fixed = raw_line
                .replace("£80px££80px££70px£                ", "£80px££80px££50px££18px£")
                .replace("§! £7px£§", "§!  §")
                .replace("§! £5px£§", "§!  §");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop1_TaxRate:") {
            let fixed = raw_line.replace("£24px£§T", "£28px£§T").replace("§! £21px£§", "§!   £10px£§");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop1_Taxes:") {
            let fixed = raw_line.replace("£2px£§R", "£9px£§R").replace("§! £7px£§", "§!  §");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop1_") {
            let fixed = raw_line.replace("£16px£§", "£23px£§").replace("§! £7px£§", "§!  §");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("Disp_Pop3:") {
            let fixed = align_disp_pop3_labor(raw_line);
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else {
            raw_line.to_string()
        };
        out.push_str(&line);
    }
    if changed > 0 {
        log!("responsive_ui: SYS-Disp_Pop_l_english.yml aligned {changed} population tooltip row(s)");
    }
    out
}

/// Replaces MT3-CN's ragged hand-typed ASCII space gaps in `Disp_Pop3` (Page 4
/// labor supply/demand/balance) with exact `£Npx£` pixel spacers so all 3 `合计`
/// headers and all 18 class rows align on one vertical column (`x = 150px`).
fn align_disp_pop3_labor(line: &str) -> String {
    let Some(first_q) = line.find('"') else {
        return line.to_string();
    };
    let Some(last_q) = line.rfind('"') else {
        return line.to_string();
    };
    if last_q <= first_q {
        return line.to_string();
    }
    let body = &line[first_q + 1..last_q];
    let mut parts = Vec::new();
    for seg in body.split("\\n") {
        let fixed = if let Some(sp) = seg.find("             §O") {
            let mut end = sp;
            while end < seg.len() && seg.as_bytes()[end] == b' ' {
                end += 1;
            }
            let prefix = seg[..sp].trim_end_matches(' ');
            format!("{prefix}£50px££18px£{}", &seg[end..])
        } else if let Some(col_end) = seg.find("§!                           ") {
            let mut val_start = col_end + "§!".len();
            while val_start < seg.len() && seg.as_bytes()[val_start] == b' ' {
                val_start += 1;
            }
            let label = &seg[..col_end + "§!".len()];
            let val = &seg[val_start..];
            let spacer = if val.contains("_RE") || val.contains("[RE_") || val.contains("_LT") || val.contains("[LT_") {
                "£80px££4px£"
            } else if val.contains("_NM") || val.contains("[NM_") {
                "£80px££21px£"
            } else {
                "£80px££37px£"
            };
            format!("{label}{spacer}{val}")
        } else {
            seg.to_string()
        };
        parts.push(fixed);
    }
    format!("{}\"{}\"{}", &line[..first_q], parts.join("\\n"), &line[last_q + 1..])
}

/// Replaces inter-column gaps `]...[` inside a single MT3 localisation row with
/// `replacement_gap`, preserving the row label prefix and trailing suffix.
fn normalize_bracket_gaps(line: &str, replacement_gap: &str) -> String {
    let Some(first_open) = line.find('[') else {
        return line.to_string();
    };
    let mut out = String::with_capacity(line.len());
    let mut pos = first_open;
    out.push_str(&line[..pos]);
    while let Some(rel_close) = line[pos..].find(']') {
        let close_end = pos + rel_close + 1;
        out.push_str(&line[pos..close_end]);
        if let Some(rel_next) = line[close_end..].find('[') {
            let next_open = close_end + rel_next;
            let gap = &line[close_end..next_open];
            if gap.contains("   ") || gap.contains("£1px£") {
                out.push_str(replacement_gap);
            } else {
                out.push_str(gap);
            }
            pos = next_open;
        } else {
            out.push_str(&line[close_end..]);
            return out;
        }
    }
    out.push_str(&line[pos..]);
    out
}

/// Aligns MT3-CN's 4 province tax rows (`province_tab1_eco8..11`) and adds a
/// crisp `4px` gap before the `¤` gold coin so the trailing digit never touches it.
fn transform_province_view_loc(text: &str) -> String {
    if !text.contains('\x10') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut changed = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let trimmed = raw_line.trim_start();
        let line = if trimmed.starts_with("province_tab1_eco8:") || trimmed.starts_with("province_tab1_eco9:") {
            let fixed = raw_line.replace("£20px£", "£16px£").replace("§!¤", "§!£4px£¤");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("province_tab1_eco10:") {
            let fixed = raw_line.replace("    £2px£", "£16px£").replace("§!¤", "§!£4px£¤");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else if trimmed.starts_with("province_tab1_eco11:") {
            let fixed = raw_line.replace("    £18px£", "£33px£").replace("§!¤", "§!£4px£¤");
            if fixed != raw_line {
                changed += 1;
            }
            fixed
        } else {
            raw_line.to_string()
        };
        out.push_str(&line);
    }
    if changed > 0 {
        log!("responsive_ui: 000_Province_View_l_english.yml aligned {changed} province tax row spacer(s)");
    }
    out
}

/// Clears MT3-CN's legacy `DateTextDay` (`DATE_DAY_SUFFIX` = `"日"`) in
/// `speed_controls.gui` because Harmony's `EU4HARMONY_DATE` already writes
/// `$YEAR$年$MONTH_NUMBER$月$DAY$日` (preventing `"1718年1月1日 日"`), and
/// shifts `DateText` right by +15px to re-center inside the date box.
fn transform_speed_controls_gui(text: &str) -> String {
    let Some((day_o, day_c)) = find_named_block(text, "instantTextBoxType", "DateTextDay") else {
        return text.to_string();
    };
    let mut edits = Vec::new();
    if !push_quoted_prop_edit(&text[day_o + 1..day_c], day_o + 1, "text", "DATE_DAY_SUFFIX", "", &mut edits) {
        return text.to_string();
    }
    if let Some((dt_o, dt_c)) = find_named_block(text, "instantTextBoxType", "DateText") {
        let dt_body = &text[dt_o + 1..dt_c];
        if find_xy_pair(dt_body, "position").is_some_and(|(_, _, x, _)| x == -360) {
            push_xy_x_edit(dt_body, dt_o + 1, "position", -345, &mut edits);
        }
    }
    log!("responsive_ui: speed_controls.gui cleared duplicate DATE_DAY_SUFFIX and centered DateText");
    apply_byte_edits(text, edits)
}

/// Fast byte prefilter for `Plan::add_to_every` before decoding `.gui` files.
fn wants_window_catalog(data: &[u8]) -> bool {
    data.windows(b"windowType".len()).any(|w| w.eq_ignore_ascii_case(b"windowType"))
        || data.windows(b"eu3dialogtype".len()).any(|w| w.eq_ignore_ascii_case(b"eu3dialogtype"))
}

/// Extracts top-level (depth-0 inside a window block) `key = value` scalar or
/// `{ ... }` properties without descending into child widgets.
fn extract_direct_window_props(body: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let bytes = body.as_bytes();
    let n = bytes.len();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'#' && !in_str {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str {
            if b == b'{' {
                depth += 1;
                i += 1;
                continue;
            }
            if b == b'}' {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if depth == 0 && (b.is_ascii_alphabetic() || b == b'_') {
                let start = i;
                while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let key = body[start..i].to_ascii_lowercase();
                let mut j = i;
                while j < n && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < n && bytes[j] == b'=' {
                    j += 1;
                    while j < n && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < n && bytes[j] == b'{' {
                        if let Some(close) = find_matching_brace(body, j) {
                            if matches!(key.as_str(), "size" | "position" | "hide_position" | "show_position") {
                                out.insert(key, body[j + 1..close].to_string());
                            }
                            i = close + 1;
                            continue;
                        }
                    } else if j < n && bytes[j] == b'"' {
                        let s = j + 1;
                        if let Some(end_rel) = body[s..].find('"') {
                            let end = s + end_rel;
                            out.insert(key, body[s..end].to_string());
                            i = end + 1;
                            continue;
                        }
                    } else {
                        let s = j;
                        while j < n && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'#' | b'{' | b'}') {
                            j += 1;
                        }
                        if j > s {
                            out.insert(key, body[s..j].to_string());
                            i = j;
                            continue;
                        }
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    out
}

fn parse_dim_pair(block: &str) -> Option<(i32, i32)> {
    let x = extract_int_in_block(block, "x").or_else(|| extract_int_in_block(block, "width"))?;
    let y = extract_int_in_block(block, "y").or_else(|| extract_int_in_block(block, "height"))?;
    Some((x, y))
}

fn is_hud_blocklisted(lower_name: &str) -> bool {
    HUD_BLOCKLIST.binary_search(&lower_name).is_ok()
}

/// Finds the opening `{` of the top-level `guiTypes = { ... }` block, ignoring
/// `#` line comments and string literals.
fn find_guitypes_open(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut in_str = false;
    let mut i = 0;
    while i < n {
        if bytes[i] == b'#' && !in_str {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str && i + 8 <= n && bytes[i..i + 8].eq_ignore_ascii_case(b"guitypes") {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let next_ok = i + 8 >= n || !(bytes[i + 8].is_ascii_alphanumeric() || bytes[i + 8] == b'_');
            if prev_ok && next_ok {
                let mut j = i + 8;
                while j < n && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < n && bytes[j] == b'=' {
                    j += 1;
                    while j < n && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < n && bytes[j] == b'{' {
                        return Some(j);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Scans top-level `windowType` and `eu3dialogtype` definitions inside
/// `guiTypes = { ... }` and returns eligible popup/dialog viewport clamping
/// entries `(lowercase_name, WindowMeta)`.
fn catalog_gui_windows(text: &str) -> Vec<(String, WindowMeta)> {
    let mut found = Vec::new();
    let Some(g_open) = find_guitypes_open(text) else {
        return found;
    };
    let Some(g_close) = find_matching_brace(text, g_open) else {
        return found;
    };

    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = g_open + 1;
    while i < g_close {
        let b = bytes[i];
        if b == b'#' && !in_str {
            while i < g_close && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str {
            if b == b'{' {
                depth += 1;
                i += 1;
                continue;
            }
            if b == b'}' {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if depth == 0 && (b.is_ascii_alphabetic() || b == b'_') {
                let start = i;
                while i < g_close && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let kind = &text[start..i];
                if kind.eq_ignore_ascii_case("windowType") || kind.eq_ignore_ascii_case("eu3dialogtype") {
                    let mut j = i;
                    while j < g_close && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < g_close && bytes[j] == b'=' {
                        j += 1;
                        while j < g_close && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j < g_close && bytes[j] == b'{' {
                            if let Some(wc) = find_matching_brace(text, j) {
                                let props = extract_direct_window_props(&text[j + 1..wc]);
                                if let Some(name) = props.get("name").filter(|n| !n.is_empty()) {
                                    let lower_name = name.to_ascii_lowercase();
                                    let fullscreen = props.get("fullscreen").is_some_and(|v| v.eq_ignore_ascii_case("yes") || v == "1");
                                    let animated = props.contains_key("hide_position") || props.contains_key("animation_time");
                                    let moveable = props.get("moveable").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("yes"));
                                    let centered = props.get("orientation").is_some_and(|v| v.eq_ignore_ascii_case("CENTER"));
                                    if !fullscreen && !animated && !is_hud_blocklisted(&lower_name) && (moveable || centered) {
                                        if let Some((raw_w, raw_h)) = props.get("size").and_then(|s| parse_dim_pair(s)) {
                                            if raw_w >= 120 && raw_h >= 100 {
                                                let (pos_x, pos_y) = props.get("position").and_then(|p| parse_dim_pair(p)).unwrap_or((0, 0));
                                                // Centered windows in EU4 occasionally declare placeholder sizes
                                                // (e.g. `1000x1000` with `pos = (-380, -290)`). Bound by `2*|pos|`
                                                // when centered with negative offsets so we never over-clamp.
                                                let (eff_w, eff_h) = if centered {
                                                    let ew = if pos_x < -80 { raw_w.min((-pos_x).saturating_mul(2)) } else { raw_w };
                                                    let eh = if pos_y < -80 { raw_h.min((-pos_y).saturating_mul(2)) } else { raw_h };
                                                    (ew.max(120), eh.max(100))
                                                } else {
                                                    (raw_w, raw_h)
                                                };
                                                found.push((lower_name, WindowMeta { width: eff_w, height: eff_h, moveable, centered }));
                                            }
                                        }
                                    }
                                }
                                i = wc + 1;
                                continue;
                            }
                        }
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    found
}

fn record_gui_windows(text: &str) {
    let entries = catalog_gui_windows(text);
    if entries.is_empty() {
        return;
    }
    let mut map = window_catalog().write().unwrap_or_else(|e| e.into_inner());
    for (name, meta) in entries {
        if map.len() < MAX_CATALOG_WINDOWS || map.contains_key(&name) {
            map.insert(name, meta);
        }
    }
}

/// Computes the clamped top-left position of a window inside the live logical
/// viewport, keeping the window below the topbar whenever vertical room allows
/// and keeping its bottom edge visible above `bottom_margin`.
fn clamp_window_position(pos: WindowPos, meta: WindowMeta, vp: ViewportBounds) -> WindowPos {
    let nx = if meta.width <= vp.width { pos.x.clamp(0, vp.width - meta.width) } else { (vp.width - meta.width) / 2 };
    let max_y = (vp.height - meta.height - vp.bottom_margin).max(0);
    let min_y = vp.topbar_margin.min(max_y);
    let ny = pos.y.clamp(min_y, max_y);
    WindowPos { x: nx, y: ny }
}

fn pack_window_pos(pos: WindowPos) -> usize {
    (pos.x as u32 as u64 | (pos.y as u32 as u64) << 32) as usize
}

fn read_window_name(m: &Memory, root: GuiWindow) -> Option<String> {
    let gui = GuiElement::from_addr(root.gui_addr())?;
    if gui.vslot(m, GuiElement::NAME).ok()? != m.at(functions::WINDOW_NAME) {
        return None;
    }
    let ptr = functions::WINDOW_NAME.call(m, [gui.addr()]).ok()?;
    let bytes = NativeString::from_addr(ptr)?.read(m).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn live_scene_size(m: &Memory) -> Option<(i32, i32)> {
    let mgr = GuiManager::current(m).ok()??;
    let scene = mgr.scene(m).ok()??;
    let [w, h] = scene.size().read_array(m).ok()?;
    (w >= 640 && h >= 480).then_some((w, h))
}

/// Clamps an already-verified top-level `GuiWindow` back into the live logical
/// viewport if showing it left it off-screen or tucked behind the topbar.
///
/// Called from `window_ordering`'s existing `WINDOW_SHOW` / root-show observers
/// on the main thread.
pub(crate) fn clamp_shown_window(m: &Memory, root: GuiWindow) {
    if !popup_clamping_enabled() || !crate::in_game(m) {
        return;
    }
    if CLAMPING_NOW.swap(true, Ordering::Acquire) {
        return;
    }
    clamp_shown_window_inner(m, root);
    CLAMPING_NOW.store(false, Ordering::Release);
}

fn clamp_shown_window_inner(m: &Memory, root: GuiWindow) {
    if !root.is_class(m, classes::WINDOW).unwrap_or(false) {
        return;
    }
    let Some(name) = read_window_name(m, root) else {
        return;
    };
    let lower_name = name.to_ascii_lowercase();
    let meta = {
        let map = window_catalog().read().unwrap_or_else(|e| e.into_inner());
        map.get(&lower_name).copied()
    };
    let Some(meta) = meta else {
        return;
    };
    let Some((sw, sh)) = live_scene_size(m) else {
        return;
    };
    let Ok([x, y]) = root.position().read_array(m) else {
        return;
    };
    let cfg = CONFIG.get().copied().unwrap_or_default();
    let vp = ViewportBounds { width: sw, height: sh, topbar_margin: cfg.topbar_margin, bottom_margin: cfg.bottom_margin };
    let current = WindowPos { x, y };
    let clamped = clamp_window_position(current, meta, vp);
    if clamped == current {
        return;
    }
    if root.vslot(m, GuiWindow::SET_POSITION).ok() != Some(m.at(functions::SET_POSITION)) {
        return;
    }
    if functions::SET_POSITION.call(m, [root.addr(), pack_window_pos(clamped)]).is_ok() {
        WINDOWS_CLAMPED.fetch_add(1, Ordering::Relaxed);
        let should_log = {
            let mut seen = logged_clamps().write().unwrap_or_else(|e| e.into_inner());
            seen.len() < MAX_LOGGED_CLAMPS && seen.insert(lower_name)
        };
        if should_log {
            log!(
                "responsive_ui: clamped top-level window {name:?} ({}x{}, mov={}, center={}) from ({},{}) -> ({},{}) in {}x{}",
                meta.width,
                meta.height,
                meta.moveable,
                meta.centered,
                current.x,
                current.y,
                clamped.x,
                clamped.y,
                sw,
                sh
            );
        }
    }
}

fn classify_province_tab_offset(lower_name: &str) -> Option<i32> {
    match lower_name {
        "provinceview_tab3_industry" => Some(PROVINCE_TAB_IND_OFFSET),
        "provinceview_tab2_population"
        | "provinceview_tab4_state"
        | "provinceview_tab5_military"
        | "provinceview_tab6_infrastructure"
        | "provinceview_tab11_trade" => Some(PROVINCE_TAB_STD_OFFSET),
        _ => None,
    }
}

fn is_province_drawer_name(lower_name: &str) -> bool {
    matches!(lower_name, "buildings_window" | "institutions_window" | "history_window" | "client_state_selection" | "transfer_occupation_window")
}

/// Dynamically docks Province View right-side drawers (`buildings_window` with
/// PopDisplay controls, `institutions_window`, `history_window`, etc.) beside
/// Column 1 when no MT3 detail tab is open, or beside Column 2 (`+540px` /
/// `+710px`) whenever an MT3 detail tab is open, preventing any overlap.
pub(crate) fn on_window_visibility_changed(m: &Memory, root: GuiWindow, shown: bool) {
    if !province_docking_active() || !crate::in_game(m) {
        return;
    }
    if PROVINCE_DOCKING_NOW.swap(true, Ordering::Acquire) {
        return;
    }
    on_window_visibility_changed_inner(m, root, shown);
    PROVINCE_DOCKING_NOW.store(false, Ordering::Release);
}

fn apply_province_docking_positions(m: &Memory, override_event: Option<(usize, bool)>) {
    let (active_offset, targets) = {
        let mut state = province_dock().lock().unwrap_or_else(|e| e.into_inner());
        if state.drawers.is_empty() {
            PROVINCE_DOCK_HAS_DRAWERS.store(false, Ordering::Release);
            return;
        }

        // Prune dead province_window and check if Province tab (vs State tab) is visible.
        let pw_visible = match state.province_window {
            Some((pw_addr, pw_last)) => match GuiWindow::from_addr(pw_addr) {
                Some(pw) if !pw.dead(m).unwrap_or(true) => {
                    if override_event == Some((pw_addr, false)) {
                        false
                    } else {
                        pw.open(m).unwrap_or(pw_last)
                    }
                }
                _ => {
                    state.province_window = None;
                    true
                }
            },
            None => true,
        };

        let mut active = 0i32;
        state.tabs.retain(|&tab_addr, &mut (offset, last_shown)| {
            let Some(tw) = GuiWindow::from_addr(tab_addr) else {
                return false;
            };
            if tw.dead(m).unwrap_or(true) {
                return false;
            }
            let open = match override_event {
                Some((ev_addr, ev_shown)) if ev_addr == tab_addr => ev_shown,
                _ => tw.open(m).unwrap_or(last_shown),
            };
            if pw_visible && open {
                active = active.max(offset);
            }
            true
        });

        let mut drawers = Vec::with_capacity(state.drawers.len());
        state.drawers.retain(|&d_addr, &mut d| {
            let Some(dw) = GuiWindow::from_addr(d_addr) else {
                return false;
            };
            if dw.dead(m).unwrap_or(true) {
                return false;
            }
            drawers.push((dw, d));
            true
        });
        PROVINCE_DOCK_HAS_DRAWERS.store(!state.drawers.is_empty(), Ordering::Release);
        (active, drawers)
    };

    for (dw, drawer) in targets {
        if dw.vslot(m, GuiWindow::SET_POSITION).ok() != Some(m.at(functions::SET_POSITION)) {
            continue;
        }
        let Ok([cur_x, cur_y]) = dw.position().read_array(m) else {
            continue;
        };
        let target = WindowPos { x: drawer.base_x + active_offset, y: drawer.base_y };
        if (cur_x != target.x || cur_y != target.y) && functions::SET_POSITION.call(m, [dw.addr(), pack_window_pos(target)]).is_ok() {
            PROVINCE_DOCK_MOVES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Reconciles Province View Column-3 drawer positions against live `GuiWindow::open`
/// state of MT3 `scripted = yes` detail tabs (which EU4 may hide directly without
/// calling `WINDOW_HIDE`). Called on input batches and frame seams with O(1) fast path.
pub(crate) fn reconcile_province_docking(m: &Memory) {
    if !PROVINCE_DOCK_HAS_DRAWERS.load(Ordering::Acquire) || !province_docking_active() || !crate::in_game(m) {
        return;
    }
    if PROVINCE_DOCKING_NOW.swap(true, Ordering::Acquire) {
        return;
    }
    apply_province_docking_positions(m, None);
    PROVINCE_DOCKING_NOW.store(false, Ordering::Release);
}

fn on_window_visibility_changed_inner(m: &Memory, root: GuiWindow, shown: bool) {
    if !root.is_class(m, classes::WINDOW).unwrap_or(false) {
        return;
    }
    let Some(name) = read_window_name(m, root) else {
        return;
    };
    let lower = name.to_ascii_lowercase();
    let addr = root.addr();

    let is_pw = lower == "province_window";
    let tab_offset = classify_province_tab_offset(&lower);
    let is_drawer = is_province_drawer_name(&lower);
    if !is_pw && tab_offset.is_none() && !is_drawer {
        return;
    }

    {
        let mut state = province_dock().lock().unwrap_or_else(|e| e.into_inner());
        if is_pw {
            state.province_window = Some((addr, shown));
        } else if let Some(offset) = tab_offset {
            state.tabs.insert(addr, (offset, shown));
        } else if is_drawer && !state.drawers.contains_key(&addr) {
            if let Ok([x, y]) = root.position().read_array(m) {
                // Only record clean native base coordinates (unshifted drawers live in 440..=620).
                if (440..=620).contains(&x) {
                    state.drawers.insert(addr, DrawerState { base_x: x, base_y: y });
                    PROVINCE_DOCK_HAS_DRAWERS.store(true, Ordering::Release);
                }
            }
        }
    }
    apply_province_docking_positions(m, Some((addr, shown)));
}

/// Retires a destroyed window from Province View docking state.
pub(crate) fn retire_window(root: GuiWindow) {
    let Some(lock) = PROVINCE_DOCK.get() else {
        return;
    };
    let addr = root.addr();
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    if state.province_window.is_some_and(|(a, _)| a == addr) {
        state.province_window = None;
    }
    state.tabs.remove(&addr);
    state.drawers.remove(&addr);
    PROVINCE_DOCK_HAS_DRAWERS.store(!state.drawers.is_empty(), Ordering::Release);
}

/// Clears all tracked Province View docking pointers on session teardown.
pub(crate) fn clear_window_docking() {
    PROVINCE_DOCK_HAS_DRAWERS.store(false, Ordering::Release);
    if let Some(lock) = PROVINCE_DOCK.get() {
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.province_window = None;
        state.tabs.clear();
        state.drawers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_viewport_parser_reads_pdx_settings_and_gui_scale() {
        let settings = "graphics={\n\tsize={\n\t\tx=1920\n\t\ty=1080\n\t}\n}\ngui_scale=1.200000\n";
        let pdx = "\"Graphics\" = {\n\t\"fullscreen_resolution\" = {\n\t\t\"value\" = \"2560x1440\"\n\t}\n}\n";
        let vp = parse_game_settings_viewport(Some(settings), Some(pdx));
        assert_eq!((vp.logical_w, vp.logical_h), (2133, 1200));
        assert!((vp.scale - 1.2).abs() < 0.001);
    }

    #[test]
    fn dead_zone_subjects_syncs_both_scaling_increments_and_avoids_income_collision() {
        let sample = r#"
guiTypes = {
	positionType = {
		name = "countrysubjectsview_scaling_large_min_inc"
		position = { x = 900 y = 148 }
	}
	positionType = {
		name = "countrysubjectsview_scaling_huge_min_inc"
		position = { x = 1440 y = 328 }
	}
	windowType = {
		name = "countrysubjectview"
		iconType = {
			name = "subjectspanel_bg_bottom"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_country_subject_bg_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_country_subject_bg_huge" }
		}
		smoothListboxType = {
			name = "subjects_listbox"
			if_resolution = { min_height = 868 max_height = 1439 size = { x = 520 y = 248 } }
			if_resolution = { min_height = 1440 size = { x = 520 y = 648 } }
		}
		windowType = {
			name = "country_subjects_info"
			iconType = {
				name = "tariff_income"
				if_resolution = { min_height = 868 max_height = 1439 position = { x = 209 y = 439 } }
				if_resolution = { min_height = 1440 position = { x = 209 y = 865 } }
			}
			iconType = {
				name = "vassal_income"
				if_resolution = { min_height = 868 max_height = 1439 position = { x = 209 y = 477 } }
				if_resolution = { min_height = 1440 position = { x = 209 y = 830 } }
			}
			instantTextBoxType = {
				name = "total_subjects_income"
				if_resolution = { min_height = 868 max_height = 1439 position = { x = 323 y = 524 } }
				if_resolution = { min_height = 1440 position = { x = 323 y = 915 } }
			}
		}
	}
}
"#;
        let spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("subjects")).copied().unwrap();
        let vp = Viewport { logical_w: 2866, logical_h: 1200, scale: 1.2, source: "test" };
        let out = transform_dead_zone_panel(spec.gui_path, sample, spec, vp, 24);
        // target_h = 1176 - 130 = 1046, bg_delta = 1319 - 1046 = 273 -> inc_new = 328 - 273 = 55, widget_delta = 0.
        // Both scaling thresholds drop to x = 868 so C++ enters the _huge branch and binds the GPU-sliced _huge bg.
        assert!(out.contains("spriteType = \"GFX_country_subject_bg_huge\""), "{out}");
        assert!(out.contains("position = { x = 868 y = 55 }"), "{out}");
        assert!(!out.contains("x = 1440"), "{out}");
        assert!(out.contains("size = { x = 520 y = 648 }"), "{out}");
        // Vassal (830+55=885) and colony (865+55=920) remain 35px apart, total (915+55=970) stays inside 1021px panel.
        assert!(out.contains("position = { x = 209 y = 865 }"), "{out}");
        assert!(out.contains("position = { x = 209 y = 830 }"), "{out}");
        assert!(out.contains("position = { x = 323 y = 915 }"), "{out}");
    }

    #[test]
    fn dead_zone_religion_diplomacy_and_macrobuild_preserve_exact_alignment() {
        let vp = Viewport { logical_w: 2866, logical_h: 1200, scale: 1.2, source: "test" };

        // Religion: bg_delta = 1284 - 1046 = 238; province_listbox = 780 - 238 = 542 (402+542=944 = gold bar),
        // show_subjects = 1190 - 238 = 952, full_unity_bg swaps to _huge.
        let rel_sample = r#"
guiTypes = {
	windowType = {
		name = "countryreligionview"
		iconType = {
			name = "religionpanel_bg_bottom"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_country_religion_view_bg_bottom_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_country_religion_view_bg_bottom_huge" }
		}
		listboxType = {
			name = "province_listbox"
			if_resolution = { max_height = 1439 min_height = 900 size = { x = 530 y = 500 } }
			if_resolution = { min_height = 1440 size = { x = 530 y = 780 } }
		}
		iconType = {
			name = "full_unity_bg"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_country_religion_view_allreligion_bg_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_country_religion_view_allreligion_bg_huge" }
		}
		checkboxType = {
			name = "show_subjects"
			if_resolution = { max_height = 1439 min_height = 900 position = { x = 40 y = 885 } }
			if_resolution = { min_height = 1440 position = { x = 40 y = 1190 } }
		}
	}
}
"#;
        let rel_spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("religion")).copied().unwrap();
        let rel_out = transform_dead_zone_panel(rel_spec.gui_path, rel_sample, rel_spec, vp, 24);
        assert!(rel_out.contains("GFX_country_religion_view_allreligion_bg_huge"), "{rel_out}");
        assert!(rel_out.contains("size = { x = 530 y = 542 }"), "{rel_out}");
        assert!(rel_out.contains("position = { x = 40 y = 952 }"), "{rel_out}");

        // Diplomacy: strips legacy_lazy_load from .gfx, skips vassal_select_window, shifts provincelist by bg_delta=263.
        let dip_gfx = "spriteTypes = {\n\tspriteType = {\n\t\tname = \"GFX_country_diplomacy_view_bg_bottom_huge\"\n\t\ttexturefile = \"gfx//interface//country_diplomacy_view_bg_bottom_huge.dds\"\n\t\tlegacy_lazy_load = no\n\t}\n}\n";
        let dip_gfx_out = transform_diplomacy_gfx(dip_gfx);
        assert!(!dip_gfx_out.contains("legacy_lazy_load"), "{dip_gfx_out}");
        assert!(dip_gfx_out.contains("country_diplomacy_view_bg_bottom_huge.dds"), "{dip_gfx_out}");

        let dip_sample = r#"
guiTypes = {
	positionType = { name = "countrydiploview_scaling_large_min_inc" position = { x = 900 y = 304 } }
	positionType = { name = "countrydiploview_scaling_huge_min_inc" position = { x = 1440 y = 304 } }
	windowType = {
		name = "countrydiplomacyview"
		iconType = {
			name = "domesticpanel_bg_bottom"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_country_diplomacy_view_bg_bottom_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_country_diplomacy_view_bg_bottom_huge" }
		}
		listboxType = {
			name = "diploopinion_list"
			if_resolution = { min_height = 868 max_height = 1439 size = { x = 230 y = 141 } }
			if_resolution = { min_height = 1440 size = { x = 240 y = 503 } }
		}
		listboxType = {
			name = "provincelist"
			if_resolution = { min_height = 868 max_height = 1439 size = { x = 205 y = 540 } }
			if_resolution = { min_height = 1440 size = { x = 205 y = 900 } }
		}
		windowType = {
			name = "vassal_select_window"
			listboxType = {
				name = "vassal_select_list"
				if_resolution = { min_height = 868 max_height = 1439 size = { x = 425 y = 500 } }
				if_resolution = { min_height = 1440 size = { x = 425 y = 680 } }
			}
		}
	}
}
"#;
        let dip_spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("diplomacy")).copied().unwrap();
        let dip_out = transform_dead_zone_panel(dip_spec.gui_path, dip_sample, dip_spec, vp, 24);
        assert!(dip_out.contains("position = { x = 868 y = 304 }"), "{dip_out}");
        assert!(!dip_out.contains("x = 1440"), "{dip_out}");
        assert!(dip_out.contains("size = { x = 240 y = 240 }"), "diploopinion_list must adopt huge x=240: {dip_out}");
        assert!(dip_out.contains("size = { x = 205 y = 637 }"), "{dip_out}");
        assert!(dip_out.contains("size = { x = 425 y = 500 }"), "vassal_select_window must stay untouched: {dip_out}");

        // Macrobuilder: zeroes both scaling_min_inc (preventing +304 overflow), shifts content_list/force_limit by bg_delta=199,
        // preserves top action_type_list/action_list.y, and expands states_tab_edicts listbox.
        let mac_sample = r#"
guiTypes = {
	positionType = { name = "macrobuildview_scaling_large_min_inc" position = { x = 900 y = 304 } }
	positionType = { name = "macrobuildview_scaling_huge_min_inc" position = { x = 1440 y = 304 } }
	windowType = {
		name = "macro_build_interface"
		iconType = {
			name = "background"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_macrobuild_view_bg_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_macrobuild_view_bg_huge" }
		}
		listboxType = {
			name = "action_type_list"
			if_resolution = { min_height = 868 max_height = 1439 position = { x = 26 y = 40 } size = { x = 264 y = 136 } }
			if_resolution = { min_height = 1440 position = { x = 26 y = 39 } size = { x = 264 y = 250 } }
		}
		listboxType = {
			name = "action_list"
			if_resolution = { min_height = 868 max_height = 1439 position = { x = 17 y = 225 } size = { x = 369 y = 232 } }
			if_resolution = { min_height = 1440 position = { x = 17 y = 314 } size = { x = 369 y = 792 } }
		}
		smoothListboxType = {
			name = "content_list"
			if_resolution = { min_height = 868 max_height = 1439 size = { x = 400 y = 426 } }
			if_resolution = { min_height = 1440 size = { x = 400 y = 1074 } }
		}
		instantTextBoxType = {
			name = "force_limit"
			if_resolution = { min_height = 868 max_height = 1439 position = { x = 28 y = 526 } }
			if_resolution = { min_height = 1440 position = { x = 28 y = 1178 } }
		}
		windowType = {
			name = "states_tab_edicts"
			smoothListboxType = {
				name = "listbox"
				size = { x = 393 y = 415 }
			}
		}
	}
}
"#;
        let mac_spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("macrobuild")).copied().unwrap();
        let mac_out = transform_dead_zone_panel(mac_spec.gui_path, mac_sample, mac_spec, vp, 24);
        assert!(mac_out.contains("position = { x = 868 y = 0 }"), "{mac_out}");
        assert!(!mac_out.contains("x = 1440"), "{mac_out}");
        assert!(mac_out.contains("position = { x = 26 y = 39 } size = { x = 264 y = 250 }"), "{mac_out}");
        assert!(mac_out.contains("position = { x = 17 y = 314 } size = { x = 369 y = 593 }"), "{mac_out}");
        assert!(mac_out.contains("size = { x = 400 y = 875 }"), "{mac_out}");
        assert!(mac_out.contains("position = { x = 28 y = 979 }"), "{mac_out}");
        assert!(mac_out.contains("size = { x = 393 y = 836 }"), "{mac_out}");
    }

    #[test]
    fn country_trade_view_widens_power_columns_and_aligns_headers() {
        let sample = r#"
guiTypes = {
	windowType = {
		name = "trade_node_item"
		instantTextBoxType = { name = "location" position = { x = 2 y = 8 } maxWidth = 116 }
		iconType = { name = "trader_mission" position = { x = 134 y = 0 } }
		iconType = { name = "income_indicator" position = { x = 166 y = 1 } }
		instantTextBoxType = { name = "income" position = { x = 190 y = 8 } maxWidth = 58 }
		instantTextBoxType = { name = "total_power" position = { x = 248 y = 8 } maxWidth = 40 }
		instantTextBoxType = { name = "current_power" position = { x = 290 y = 8 } maxWidth = 40 }
		instantTextBoxType = { name = "current_value" position = { x = 333 y = 8 } maxWidth = 55 }
	}
	windowType = {
		name = "trade_node_list_window"
		guiButtonType = { name = "sort_total_power" position = { x = 304 y = 1 } }
		guiButtonType = { name = "sort_current_power" position = { x = 342 y = 1 } }
	}
}
"#;
        let out = transform_country_trade_view(sample);
        assert!(out.contains("name = \"total_power\" position = { x = 224 y = 8 } maxWidth = 54"), "{out}");
        assert!(out.contains("name = \"current_power\" position = { x = 278 y = 8 } maxWidth = 52"), "{out}");
        assert!(out.contains("name = \"sort_total_power\" position = { x = 283 y = 1 }"), "{out}");
    }

    #[test]
    fn outliner_and_atlas_transforms_respect_viewport() {
        let outliner = r#"
guiTypes = {
	windowType = {
		name = "outliner"
		size = { x = 306 y = 75 }
	}
	windowType = {
		name = "outliner_configuration"
		position = { x = -500 y = 50 }
		# size = { x = 192 y = 345 }
		size = { x = 205 y = 400 }
		listboxType = {
			name = "outliner_configuration_list"
			# size = { x = 145 y = 350 }
			size = { x = 145 y = 360 }
		}
		guiButtonType = {
			name = "close_button"
			# position = { x = 22 y = 294 }
			position = { x = 28 y = 368 }
		}
	}
	windowType = {
		name = "outliner_configuration_entry"
		instantTextBoxType = {
			name = "outliner_list_text"
			maxWidth = 172
		}
	}
	windowType = {
		name = "outliner_province_entry"
		instantTextBoxType = {
			name = "entry_text"
			position = { x = 76 y = 0 }
			maxWidth = 154
		}
	}
}
"#;
        let vp1200 = Viewport { logical_w: 2133, logical_h: 1200, scale: 1.2, source: "test" };
        let out = transform_outliner_gui(outliner, vp1200, 24);
        assert!(out.contains("# size = { x = 192 y = 345 }"), "comment must remain intact: {out}");
        assert!(out.contains("position = { x = -560 y = 50 }"), "{out}");
        assert!(out.contains("size = { x = 260 y = 680 }"), "{out}");
        assert!(out.contains("size = { x = 200 y = 636 }"), "{out}");
        assert!(out.contains("position = { x = 55 y = 648 }"), "{out}");
        assert!(out.contains("maxWidth = 215"), "{out}");
        assert!(out.contains("maxWidth = 214"), "{out}");

        let atlas = r#"
guiTypes = {
	windowType = {
		name = "topbar"
		instantTextBoxType = { name = "text_merchants" position = { x = 179 y = 77 } maxWidth = 64 }
		iconType = { name = "icon_ADM" position = { x = 374 y = 10 } }
		instantTextBoxType = { name = "text_ADM" position = { x = 403 y = 12 } maxWidth = 34 }
		iconType = { name = "icon_manpower" position = { x = 554 y = 42 } scale = 0.952 }
		instantTextBoxType = { name = "text_manpower" position = { x = 581 y = 42 } maxWidth = 45 }
		iconType = { name = "icon_sailors" position = { x = 557 y = 73 } }
		instantTextBoxType = { name = "text_sailors" position = { x = 581 y = 71 } maxWidth = 45 }
		instantTextBoxType = { name = "mtui_tb_pop" position = { x = 1015 y = 12 } maxWidth = 58 }
		instantTextBoxType = { name = "mtui_tb_no_loy" position = { x = 1105 y = 42 } maxWidth = 38 }
	}
	windowType = {
		name = "mtui_atlas_window"
		position = { x = -528 y = -364 }
		size = { x = 1056 y = 727 }
		guiButtonType = { name = "mtui_atlas_bg" position = { x = 0 y = 0 } }
		iconType = { name = "ring" position = { x = 80 y = 31 } scale = 1.1 }
		instantTextBoxType = { name = "lbl" position = { x = 44 y = 90 } maxWidth = 100 maxHeight = 20 format = centre }
		instantTextBoxType = { name = "mtui_at_b_tx_adm_v" position = { x = 500 y = 378 } maxWidth = 58 maxHeight = 20 format = centre }
	}
}
"#;
        // At 1200 logical height with expand_panels=false, Atlas fits cleanly (no change).
        assert_eq!(transform_topbar_atlas(atlas, vp1200, false), atlas);
        // With expand_panels=true on 2457x1028 (`gui_scale=1.40`), Topbar widens and Atlas scales up ~1.235x cleanly.
        let vp140 = Viewport { logical_w: 2457, logical_h: 1028, scale: 1.4, source: "test" };
        let atlas_big = transform_topbar_atlas(atlas, vp140, true);
        assert!(atlas_big.contains("name = \"text_merchants\" position = { x = 179 y = 73 }"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"icon_ADM\" position = { x = 370 y = 10 }"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"text_ADM\" position = { x = 396 y = 12 } maxWidth = 44"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"icon_manpower\" position = { x = 550 y = 44 } scale = 0.78"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"text_manpower\" position = { x = 569 y = 42 } maxWidth = 59"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"icon_sailors\" position = { x = 550 y = 73 }"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"text_sailors\" position = { x = 573 y = 71 } maxWidth = 55"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"mtui_tb_pop\" position = { x = 1010 y = 12 } maxWidth = 64"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"mtui_tb_no_loy\" position = { x = 1098 y = 42 } maxWidth = 44"), "{atlas_big}");
        assert!(atlas_big.contains("size = { x = 1304 y = 898 }"), "{atlas_big}");
        assert!(atlas_big.contains("quadTextureSprite = \"GFX_event_bg_transparency\""), "{atlas_big}");
        assert!(atlas_big.contains("name = \"mtui_atlas_bg_scaled\" spriteType = \"GFX_mtui_atlas_bg\""), "{atlas_big}");
        assert!(atlas_big.contains("scale = 1.235"), "{atlas_big}");
        assert!(atlas_big.contains("scale = 1.359"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"lbl\" position = { x = 52 y = 111 } maxWidth = 128"), "{atlas_big}");
        assert!(atlas_big.contains("name = \"mtui_at_b_tx_adm_v\" position = { x = 611 y = 467 } maxWidth = 76"), "{atlas_big}");
        // At 860 logical height, Atlas top would be 66 < 112 -> clamped to -318.
        let vp860 = Viewport { logical_w: 1528, logical_h: 860, scale: 1.67, source: "test" };
        assert!(transform_topbar_atlas(atlas, vp860, true).contains("y = -318"));

        let bud_gfx = "spriteTypes = { textSpriteType = { name = \"GFX_mtui_atlas_bud_pill_46x22\" } }";
        assert_eq!(transform_atlas_budget_gfx(bud_gfx, vp860), bud_gfx);
        assert!(transform_atlas_budget_gfx(bud_gfx, vp140).contains("spriteType = { name = \"GFX_mtui_atlas_bud_pill_46x22\" }"));

        let core_gui = "guiTypes = { textBoxType = { name = \"ToolTip\" maxWidth = 580 maxHeight = 300 } }";
        assert!(transform_core_tooltip(core_gui).contains("maxWidth = 720"));

        let disp_pop = concat!(
            " \x10Disp\n",
            " Disp_Pop0_PopTotal: \"t [GV_SF_Total]    [GV_RE_Total]     [GV_NM_Total]\\n\"\n",
            " Disp_Pop0_PopRatio: \"r:£10px£ §T[GV_SF_Ratio]      [GV_RE_Ratio]       [GV_NM_Ratio]\\n\"\n",
            " Disp_Pop0_IdealSize: \"i                             £3px£§Y[a]  [b]§!\\n\"\n",
            " Disp_Pop1_Header: \"\\n                            £mod_pop_SF£\\n\"\n",
            " Disp_Pop1_Wealth: \"w£16px£§v[a]§! £7px£§v[b]§!\\n\"\n",
            " Disp_Pop1_TaxRate: \"t£24px£§T[a]§! £21px£§T[b]§!\\n\"\n",
            " Disp_Pop3: \"\x10a\x10b             §O\x10c§!\\n",
            "§Y\x10a\x10b§!                           §Y[GV_WK_SF]§!\\n",
            "§T\x10a\x10b\x10c\x10d§!                               §Y[GV_WK_RE]§!\"\n",
        );
        let disp_out = transform_disp_pop_loc(disp_pop);
        assert!(disp_out.contains("[GV_SF_Total]  [GV_RE_Total]  [GV_NM_Total]"), "{disp_out}");
        assert!(disp_out.contains("r:£20px£ §T[GV_SF_Ratio]   £3px£[GV_RE_Ratio]   £3px£[GV_NM_Ratio]"), "{disp_out}");
        assert!(disp_out.contains("i£80px££21px£§Y[a]  £3px£[b]§!"), "{disp_out}");
        assert!(disp_out.contains("\\n                 £mod_pop_SF£"), "{disp_out}");
        assert!(disp_out.contains("w£23px£§v[a]§!  §v[b]§!"), "{disp_out}");
        assert!(disp_out.contains("t£28px£§T[a]§!   £10px£§T[b]§!"), "{disp_out}");
        assert!(disp_out.contains("£50px££18px£§O"), "{disp_out}");
        assert!(disp_out.contains("§!£80px££37px£§Y[GV_WK_SF]§!"), "{disp_out}");
        assert!(disp_out.contains("§!£80px££4px£§Y[GV_WK_RE]§!"), "{disp_out}");

        let spd = concat!(
            "guiTypes = { instantTextBoxType = { name = \"DateText\" position = { x = -360 y = 13 } } ",
            "instantTextBoxType = { name = \"DateTextDay\" text = \"DATE_DAY_SUFFIX\" } }",
        );
        let spd_out = transform_speed_controls_gui(spd);
        assert!(spd_out.contains("x = -345"), "{spd_out}");
        assert!(spd_out.contains("text = \"\""), "{spd_out}");

        let pv_loc = concat!(
            " province_tab1_eco8: \"\x10z£20px£§G[w]§!¤\"\n",
            " province_tab1_eco10: \"\x10a    £2px£§R[x]§!¤\"\n",
            " province_tab1_eco11: \"\x10b    £18px£§R[y]§!¤\"\n",
        );
        let pv_loc_out = transform_province_view_loc(pv_loc);
        assert!(pv_loc_out.contains("£16px£§G[w]§!£4px£¤"), "{pv_loc_out}");
        assert!(pv_loc_out.contains("£16px£§R[x]§!£4px£¤"), "{pv_loc_out}");
        assert!(pv_loc_out.contains("£33px£§R[y]§!£4px£¤"), "{pv_loc_out}");
    }

    #[test]
    fn province_view_ultrawide_multi_column_and_economy_widening() {
        let vp_uw = Viewport { logical_w: 2866, logical_h: 1200, scale: 1.2, source: "test" };
        let vp_small = Viewport { logical_w: 1600, logical_h: 900, scale: 1.2, source: "test" };

        let ext = r#"
custom_window = {
	name = province_tab1
	potential = {
		FROM = { NOT = { OR = { has_country_flag = selected_tab2 has_country_flag = selected_tab3 } } }
	}
}
custom_window = {
	name = provinceview_tab2_population
	potential = { FROM = { has_country_flag = selected_tab2 } }
}
"#;
        assert_eq!(transform_provinceview_extension(ext, vp_small), ext);
        let ext_out = transform_provinceview_extension(ext, vp_uw);
        assert!(ext_out.contains("potential = { always = yes }"), "{ext_out}");
        assert!(ext_out.contains("has_country_flag = selected_tab2"), "tab2 trigger must remain intact: {ext_out}");

        let pv = r#"
guiTypes = {
	windowType = {
		name = "provinceview"
		OverlappingElementsBoxType = {
			name = "modifiers"
			position = { x = 25 y = -161 }
			size = { x = 470 y = 35 }
			format = left
			spacing = 3
		}
		windowType = {
			name = "province_window"
			windowType = {
				name = "province_tab1"
				windowType = {
					name = "province_tab1_pop"
					instantTextBoxType = { name = "province_tab1_pop2_a" position = { x = 105 y = 101 } maxWidth = 90 format = center }
				}
				windowType = {
					name = "province_tab1_pol"
					instantTextBoxType = { name = "province_tab1_pol1_b" position = { x = 52 y = 40 } maxWidth = 60 }
					instantTextBoxType = { name = "province_tab1_pol5_2" position = { x = 132 y = 80 } maxWidth = 120 }
				}
				windowType = {
					name = "province_tab1_eco"
					instantTextBoxType = { name = "province_tab1_eco_total_resource" position = { x = 44 y = 37 } maxWidth = 140 }
					instantTextBoxType = { name = "province_tab1_eco_total_industry" position = { x = 48 y = 77 } maxWidth = 140 }
					instantTextBoxType = { name = "province_tab1_eco8" position = { x = 180 y = 36 } maxWidth = 145 }
				}
				windowType = {
					name = "province_tab1_mil"
					instantTextBoxType = { name = "province_tab1_mil1" position = { x = 29 y = 80 } maxWidth = 140 }
				}
				instantTextBoxType = { name = "manpower_value" position = { x = 102 y = 694 } maxWidth = 64 }
			}
			windowType = {
				name = "provinceview_tab2_population"
				position = { x = -2 y = 44 }
				instantTextBoxType = { name = "tab2_sf_1" position = { x = 15 y = 100 } maxWidth = 75 }
				instantTextBoxType = { name = "tab2_sf_labor_1" position = { x = 39 y = 383 } maxWidth = 50 format = center }
				windowType = {
					name = "tab2_income"
					instantTextBoxType = { name = "tab2_icome_sf" position = { x = 47 y = 0 } maxWidth = 100 format = left }
				}
				windowType = {
					name = "tab2_food_life"
					instantTextBoxType = { name = "tab2_food_1" position = { x = 40 y = 10 } maxWidth = 70 }
				}
			}
			windowType = {
				name = "provinceview_tab3_industry"
				position = { x = 0 y = 44 }
				windowType = {
					name = "provinceview_tab3_0_window"
					instantTextBoxType = { name = "provinceview_tab3_0_text_1" position = { x = 10 y = 20 } maxWidth = 58 }
					instantTextBoxType = { name = "provinceview_tab3_0_text_2" position = { x = 80 y = 20 } maxWidth = 58 }
				}
			}
			windowType = {
				name = "provinceview_tab4_state"
				position = { x = 0 y = 44 }
				instantTextBoxType = { name = "provinceview_tab4_state_peasants" position = { x = 22 y = 146 } maxWidth = 145 }
			}
			windowType = {
				name = "provinceview_tab5_military"
				position = { x = 0 y = 44 }
				instantTextBoxType = { name = "provinceview_tab5_military_na_2" position = { x = 186 y = 124 } maxWidth = 143 }
			}
			windowType = {
				name = "provinceview_tab11_trade"
				position = { x = 0 y = 44 }
				instantTextBoxType = { name = "provinceview_tab11_bought" position = { x = 29 y = 378 } maxWidth = 152 }
				instantTextBoxType = { name = "provinceview_tab11_bought_q" position = { x = 183 y = 378 } maxWidth = 53 }
			}
			instantTextBoxType = { name = "nvlmat" text = "Naval Mat." }
			guiButtonType = { name = "button_diploaction" buttonText = "_         Diplomacy" }
		}
	}
	windowType = {
		name = "province_modifier_item"
		size = { x = 32 y = 32 }
		iconType = { name = "prov_modifier_bg" scale = 1.1 }
		iconType = { name = "icon" position = { x = -2 y = 0 } scale = 0.55 }
	}
}
"#;
        assert_eq!(transform_provinceview_gui(pv, vp_small), pv);
        let pv_out = transform_provinceview_gui(pv, vp_uw);
        assert!(pv_out.contains("position = { x = 26 y = -159 }"), "{pv_out}");
        assert!(pv_out.contains("size = { x = 466 y = 35 }"), "{pv_out}");
        assert!(pv_out.contains("format = center"), "{pv_out}");
        assert!(pv_out.contains("spacing = 1"), "{pv_out}");
        assert!(pv_out.contains("size = { x = 25 y = 25 }"), "{pv_out}");
        assert!(pv_out.contains("scale = 0.85"), "{pv_out}");
        assert!(pv_out.contains("position = { x = -1 y = 0 } scale = 0.43"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_pop2_a\" position = { x = 102 y = 101 } maxWidth = 88 format = right"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_pol1_b\" position = { x = 44 y = 40 } maxWidth = 76"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_pol5_2\" position = { x = 129 y = 80 } maxWidth = 142"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_eco_total_resource\" position = { x = 52 y = 35 } maxWidth = 123"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_eco_total_industry\" position = { x = 52 y = 76 } maxWidth = 123"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_eco8\" position = { x = 179 y = 35 } maxWidth = 154"), "{pv_out}");
        assert!(pv_out.contains("name = \"province_tab1_mil1\" position = { x = 28 y = 80 } maxWidth = 160"), "{pv_out}");
        assert!(pv_out.contains("name = \"manpower_value\" position = { x = 86 y = 694 } maxWidth = 78"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab2_population\"\n\t\t\t\tposition = { x = 552 y = 37 }"), "{pv_out}");
        assert!(pv_out.contains("name = \"tab2_sf_1\" position = { x = 12 y = 100 } maxWidth = 78"), "{pv_out}");
        assert!(pv_out.contains("name = \"tab2_sf_labor_1\" position = { x = 36 y = 383 } maxWidth = 54 format = right"), "{pv_out}");
        assert!(pv_out.contains("name = \"tab2_icome_sf\" position = { x = 45 y = 0 } maxWidth = 72 format = right"), "{pv_out}");
        assert!(pv_out.contains("name = \"tab2_food_1\" position = { x = 37 y = 10 } maxWidth = 76"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab3_industry\"\n\t\t\t\tposition = { x = 554 y = 37 }"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab3_0_text_1\" position = { x = 10 y = 20 } maxWidth = 72"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab3_0_text_2\" position = { x = 67 y = 20 } maxWidth = 72"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab4_state_peasants\" position = { x = 19 y = 146 } maxWidth = 153"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab5_military_na_2\" position = { x = 184 y = 124 } maxWidth = 150"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab11_bought\" position = { x = 29 y = 378 } maxWidth = 136"), "{pv_out}");
        assert!(pv_out.contains("name = \"provinceview_tab11_bought_q\" position = { x = 168 y = 378 } maxWidth = 68"), "{pv_out}");
        // Without MT3-CN legacy `\x10` markers, English labels must remain untouched.
        assert!(pv_out.contains("text = \"Naval Mat.\""), "{pv_out}");
        assert!(pv_out.contains("buttonText = \"_         Diplomacy\""), "{pv_out}");
        // With MT3-CN `\x10` markers, PopDisplay hardcoded English labels are restored to Chinese.
        let pv_cn = format!("{pv}\n# \x10cn");
        let pv_cn_out = transform_provinceview_gui(&pv_cn, vp_uw);
        assert!(pv_cn_out.contains("text = \"海军物资\""), "{pv_cn_out}");
        assert!(pv_cn_out.contains("buttonText = \"_         外交\""), "{pv_cn_out}");

        // At gui_scale = 1.40 on 3440x1440 (`2457x1028`), dead-zone panels must shrink cleanly below _large to avoid bottom clipping.
        let vp140 = Viewport { logical_w: 2457, logical_h: 1028, scale: 1.4, source: "test" };
        assert_eq!(assess_gui_scale(vp140).tier, ScaleTier::Responsive);
        let rel_spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("religion")).copied().unwrap();
        let rel_140 = r#"
guiTypes = {
	windowType = {
		name = "countryreligionview"
		iconType = {
			name = "religionpanel_bg_bottom"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_country_religion_view_bg_bottom_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_country_religion_view_bg_bottom_huge" }
		}
		listboxType = {
			name = "province_listbox"
			if_resolution = { max_height = 1439 min_height = 900 size = { x = 530 y = 500 } }
			if_resolution = { min_height = 1440 size = { x = 530 y = 780 } }
		}
		checkboxType = {
			name = "show_subjects"
			if_resolution = { max_height = 1439 min_height = 900 position = { x = 40 y = 885 } }
			if_resolution = { min_height = 1440 position = { x = 40 y = 1190 } }
		}
	}
}
"#;
        // avail_h = 1004, target_h = 874 (< large 940), bg_delta = 1284 - 874 = 410 -> listbox = 370, show_subjects = 780.
        let rel_140_out = transform_dead_zone_panel(rel_spec.gui_path, rel_140, rel_spec, vp140, 24);
        assert!(rel_140_out.contains("size = { x = 530 y = 370 }"), "{rel_140_out}");
        assert!(rel_140_out.contains("position = { x = 40 y = 780 }"), "{rel_140_out}");

        let eco = r#"
guiTypes = {
	windowType = {
		name = "countryeconomyview"
		listboxType = { name = "incomes_listbox" size = { x = 180 y = 300 } }
		instantTextBoxType = { name = "incomes_total_text" position = { x = 38 y = 373 } maxWidth = 140 }
		instantTextBoxType = { name = "balance_title" position = { x = 290 y = 445 } maxWidth = 92 }
		instantTextBoxType = { name = "balance" position = { x = 380 y = 441 } maxWidth = 104 }
	}
	windowType = {
		name = "countryeconomyview_listitem"
		instantTextBoxType = { name = "name" maxWidth = 200 }
		instantTextBoxType = { name = "value" position = { x = 170 y = -1 } maxWidth = 54 }
	}
}
"#;
        let eco_out = transform_country_economy_view(eco);
        assert!(eco_out.contains("size = { x = 230 y = 300 }"), "{eco_out}");
        assert!(eco_out.contains("name = \"incomes_total_text\" position = { x = 38 y = 373 } maxWidth = 122"), "{eco_out}");
        assert!(eco_out.contains("name = \"balance_title\" position = { x = 290 y = 445 } maxWidth = 74"), "{eco_out}");
        assert!(eco_out.contains("position = { x = 348 y = 441 } maxWidth = 136"), "{eco_out}");
        assert!(eco_out.contains("position = { x = 136 y = -1 } maxWidth = 88"), "{eco_out}");
    }

    #[test]
    fn dead_zone_missions_adapts_mt3_and_skips_vanilla_without_1440_pairs() {
        let vp = Viewport { logical_w: 2866, logical_h: 1200, scale: 1.2, source: "test" };
        let spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("missions")).copied().unwrap();

        let mt3_missions = r#"
guiTypes = {
	positionType = { name = "countrymissionsview_scaling_large_min_inc" position = { x = 900 y = 335 } }
	positionType = { name = "countrymissionsview_scaling_huge_min_inc" position = { x = 1440 y = 335 } }
	windowType = {
		name = "countrymissionsview"
		iconType = {
			name = "domesticpanel_bg"
			if_resolution = { min_height = 868 max_height = 1439 spriteType = "GFX_country_mission_view_bg_large" }
			if_resolution = { min_height = 1440 spriteType = "GFX_country_mission_view_bg_huge" }
		}
		smoothListboxType = {
			name = "countrymissionsview_missions_gridbox_listbox"
			if_resolution = { min_height = 868 max_height = 1439 size = { x = 1045 y = 412 } }
			if_resolution = { min_height = 1440 size = { x = 1045 y = 793 } }
		}
		OverlappingElementsBoxType = {
			name = "countrymissionsview_country_list"
			if_resolution = { min_height = 868 max_height = 1439 position = { x = 39 y = -64 } }
			if_resolution = { min_height = 1440 position = { x = 39 y = -83 } }
		}
	}
}
"#;
        // target_h = 1176 - 130 = 1046, bg_delta = 1334 - 1046 = 288 -> listbox = 793 - 288 = 505.
        let out = transform_dead_zone_panel(spec.gui_path, mt3_missions, spec, vp, 24);
        assert!(out.contains("GFX_country_mission_view_bg_huge"), "{out}");
        assert!(out.contains("position = { x = 868 y = 335 }"), "{out}");
        assert!(!out.contains("x = 1440"), "{out}");
        assert!(out.contains("size = { x = 1045 y = 505 }"), "{out}");
        assert!(out.contains("position = { x = 39 y = -83 }"), "{out}");

        // Vanilla missions file without 1439/1440 pairs must stay completely untouched.
        let vanilla_missions = r#"
guiTypes = {
	positionType = { name = "countrymissionsview_scaling_large_min_inc" position = { x = 900 y = 186 } }
	positionType = { name = "countrymissionsview_scaling_huge_min_inc" position = { x = 1080 y = 402 } }
	windowType = {
		name = "countrymissionsview"
		iconType = { name = "domesticpanel_bg" spriteType = "GFX_country_mission_view_bg" }
	}
}
"#;
        assert_eq!(transform_dead_zone_panel(spec.gui_path, vanilla_missions, spec, vp, 24), vanilla_missions);
    }

    #[test]
    fn gui_window_catalog_extracts_popups_and_bounds_centered_placeholders() {
        let sample = r#"
guiTypes = {
	windowType = {
		name = "topbar"
		fullScreen = yes
		size = { x = 2048 y = 100 }
	}
	windowType = {
		name = "countrydiplomacyview"
		hide_position = { x = -600 y = 140 }
		animation_time = 300
		size = { x = 582 y = 928 }
		moveable = 0
	}
	windowType = {
		name = "modifier_window"
		position = { x = -380 y = -290 }
		size = { x = 1000 y = 1000 }
		Orientation = "CENTER"
		moveable = 0
	}
	windowType = {
		name = "EventWindow"
		position = { x = 0 y = -250 }
		size = { x = 564 y = 620 }
		Orientation = "CENTER"
		moveable = 1
	}
	eu3dialogtype = {
		name = "DefaultDialog"
		position = { x = -225 y = -160 }
		size = { x = 500 y = 320 }
		Orientation = "CENTER"
		moveable = 1
	}
}
"#;
        let map: HashMap<String, WindowMeta> = catalog_gui_windows(sample).into_iter().collect();
        assert!(!map.contains_key("topbar"), "fullscreen HUD must be skipped");
        assert!(!map.contains_key("countrydiplomacyview"), "sliding animated panels must be skipped");
        assert_eq!(map.get("modifier_window"), Some(&WindowMeta { width: 760, height: 580, moveable: false, centered: true }));
        assert_eq!(map.get("eventwindow"), Some(&WindowMeta { width: 564, height: 620, moveable: true, centered: true }));
        assert_eq!(map.get("defaultdialog"), Some(&WindowMeta { width: 450, height: 320, moveable: true, centered: true }));
    }

    #[test]
    fn clamp_window_position_keeps_popups_below_topbar_and_inside_viewport() {
        let vp1200 = ViewportBounds { width: 2866, height: 1200, topbar_margin: 96, bottom_margin: 24 };
        let hre = WindowMeta { width: 750, height: 740, moveable: true, centered: true };
        // Already centered and inside bounds -> untouched.
        assert_eq!(clamp_window_position(WindowPos { x: 808, y: 230 }, hre, vp1200), WindowPos { x: 808, y: 230 });
        // Dragged off right and bottom -> clamped cleanly back inside.
        assert_eq!(clamp_window_position(WindowPos { x: 2500, y: 800 }, hre, vp1200), WindowPos { x: 2116, y: 436 });
        // High gui_scale (logical_h = 840): relaxes topbar_margin smoothly so bottom stays above bottom_margin.
        let vp840 = ViewportBounds { width: 1493, height: 840, topbar_margin: 96, bottom_margin: 24 };
        assert_eq!(clamp_window_position(WindowPos { x: 100, y: 50 }, hre, vp840), WindowPos { x: 100, y: 76 });
        // Window taller than viewport -> top anchored at 0 so title bar stays reachable.
        let vp700 = ViewportBounds { width: 1244, height: 700, topbar_margin: 96, bottom_margin: 24 };
        assert_eq!(clamp_window_position(WindowPos { x: -40, y: -20 }, hre, vp700), WindowPos { x: 0, y: 0 });
    }

    #[test]
    fn scale_advisor_classifies_tiers_and_recommends_sweet_spot() {
        // 3440x1440 @ 1.20 -> 2866x1200 (Responsive, recommends 1.20).
        let uw = assess_gui_scale(Viewport { logical_w: 2866, logical_h: 1200, scale: 1.2, source: "test" });
        assert_eq!(uw.tier, ScaleTier::Responsive);
        assert!((uw.recommended_scale - 1.2).abs() < 0.01);

        // 3840x2160 @ 1.00 -> Tiny, recommends 1.50 (logical_h = 1440).
        let uhd_tiny = assess_gui_scale(Viewport { logical_w: 3840, logical_h: 2160, scale: 1.0, source: "test" });
        assert_eq!(uhd_tiny.tier, ScaleTier::Tiny);
        assert!((uhd_tiny.recommended_scale - 1.5).abs() < 0.01);

        // 2560x1440 @ 1.80 -> 1422x800 (Cramped, recommends 1.20).
        let qhd_cramped = assess_gui_scale(Viewport { logical_w: 1422, logical_h: 800, scale: 1.8, source: "test" });
        assert_eq!(qhd_cramped.tier, ScaleTier::Cramped);
        assert!((qhd_cramped.recommended_scale - 1.2).abs() < 0.01);
    }

    #[test]
    fn hud_blocklist_is_sorted_for_binary_search() {
        assert!(HUD_BLOCKLIST.windows(2).all(|w| w[0] < w[1]), "HUD_BLOCKLIST must remain sorted ASCII-ascending");
    }
}

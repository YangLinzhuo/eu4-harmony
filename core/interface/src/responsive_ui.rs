//! Responsive UI layout adaptation for high-DPI displays and MEIOU & Taxes 3.0.
//!
//! Operates strictly in memory via Harmony's PhysFS `.gui` splice pipeline and
//! `eu4_harmony_core_render::hd_textures`'s GPU vertical background slicing —
//! zero mod files are modified on disk.
//!
//! Implements Layer B (B-M1):
//! 1. **Continuous `if_resolution` dead-zone interpolation**: MT3 panels define
//!    `_large` (`868..1439`, ~632–950 px) and `_huge` (`>= 1440`, ~1225–1319 px)
//!    tiers, leaving 2K@1.2 (`logical_h = 1200`) and 4K@1.8 (`logical_h = 1200`)
//!    trapped in small `_large` layouts. We smoothly interpolate every paired
//!    `(max_height = 1439, min_height = 1440)` `size`/`position` block to fit
//!    the exact live logical screen height `logical_h - bottom_margin` and crop
//!    the `_huge` panel background on the GPU preserving ornate top/bottom art.
//! 2. **Trade view number truncation fix**: widens cramped `total_power` (40px),
//!    `current_power` (40px), `current_value` (55px), and stat/ship-power boxes
//!    in `countrytradeview.gui` and `tradeinterface.gui`, aligning sort headers.
//! 3. **Outliner, Government, Province View & MT3 Atlas safety**: expands
//!    `outliner_configuration` height on tall screens, guards `countrygovernmentview`
//!    scaling bounds, and prevents `mtui_atlas_window` from sliding under the
//!    topbar at high `gui_scale`.
use eu4_harmony_core_native::physfs;
use eu4_harmony_core_native::splice::{Addition, Plan};
use eu4_harmony_core_render::hd_textures::{self, AdaptiveBgSpec};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    enabled: bool,
    expand_panels: bool,
    fix_trade_numbers: bool,
    clamp_popups: bool,
    bottom_margin: i32,
    override_logical_h: Option<i32>,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: true, expand_panels: true, fix_trade_numbers: true, clamp_popups: true, bottom_margin: 24, override_logical_h: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Viewport {
    logical_w: i32,
    logical_h: i32,
    scale: f32,
    source: &'static str,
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
];

static CONFIG: OnceLock<Config> = OnceLock::new();
static FALLBACK_VIEWPORT: OnceLock<Viewport> = OnceLock::new();
static VIEWPORT_LOGGED: AtomicBool = AtomicBool::new(false);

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

fn load_config(game_dir: &Path, user_dir: &Path) -> Config {
    let mut cfg = Config::default();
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

fn resolve_viewport(cfg: Config) -> Viewport {
    let mut vp = hd_textures::live_viewport()
        .map(|(logical_w, logical_h, scale)| Viewport { logical_w, logical_h, scale, source: "live-scene" })
        .unwrap_or_else(|| *FALLBACK_VIEWPORT.get().unwrap_or(&Viewport { logical_w: 1920, logical_h: 1080, scale: 1.0, source: "default" }));
    if let Some(h) = cfg.override_logical_h {
        vp.logical_h = h;
        vp.source = "override";
    }
    if !VIEWPORT_LOGGED.swap(true, Ordering::Relaxed) {
        log!(
            "responsive_ui: active logical viewport {}x{} (scale={:.2}, source={}, margin={})",
            vp.logical_w,
            vp.logical_h,
            vp.scale,
            vp.source,
            cfg.bottom_margin
        );
    }
    vp
}

/// Initializes responsive UI configuration and fallback settings-based viewport
/// during startup (before `.gui` splicing runs).
pub fn init(game_dir: &Path, user_dir: &Path) {
    let cfg = load_config(game_dir, user_dir);
    let _ = CONFIG.set(cfg);
    let settings_txt = fs::read_to_string(user_dir.join("settings.txt")).ok();
    let pdx_settings_txt = fs::read_to_string(user_dir.join("pdx_settings.txt")).ok();
    let fb = parse_game_settings_viewport(settings_txt.as_deref(), pdx_settings_txt.as_deref());
    let _ = FALLBACK_VIEWPORT.set(fb);
    if !cfg.enabled {
        log!("responsive_ui: disabled by configuration");
    }
}

/// Startup report summary line.
pub fn status_line() -> Option<String> {
    let cfg = *CONFIG.get()?;
    if !cfg.enabled {
        return Some("Responsive UI: disabled".to_string());
    }
    let fb = FALLBACK_VIEWPORT.get();
    let vp_hint = fb.map_or_else(String::new, |v| format!(", settings viewport ~{}x{} @ {:.2}x", v.logical_w, v.logical_h, v.scale));
    Some(format!(
        "Responsive UI: enabled (panels={}, trade_fix={}, clamp={}, margin={}{})",
        cfg.expand_panels, cfg.fix_trade_numbers, cfg.clamp_popups, cfg.bottom_margin, vp_hint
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
                what: "responsive outliner configuration expansion",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_outliner_gui(text, vp, cfg.bottom_margin))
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
    }

    if cfg.clamp_popups {
        plan.add(
            &physfs::normalize("interface/topbar.gui"),
            Addition::DynamicEdit {
                what: "MT3 Atlas window topbar clearance clamp",
                edit: Arc::new(move |_path, text| {
                    let vp = resolve_viewport(cfg);
                    Ok(transform_topbar_atlas(text, vp))
                }),
            },
        );
    }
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
    // Only adapt inside the dead zone `(large_bottom + 20 .. 1440)`.
    if vp.logical_h >= 1440 || avail_h <= large_bottom + 20 || huge_bottom <= large_bottom {
        return text.to_string();
    }
    let target_primary_h = (avail_h - spec.bg_screen_top).clamp(spec.primary_large_h as i32, spec.primary_huge_h as i32);
    let bg_delta = spec.primary_huge_h as i32 - target_primary_h;
    if bg_delta < 0 {
        return text.to_string();
    }

    let Some((win_open, win_close)) = find_named_block(text, "windowType", spec.main_window) else {
        return text.to_string();
    };
    let win_body = &text[win_open + 1..win_close];
    let skip_ranges: Vec<(usize, usize)> = spec
        .skip_subwindows
        .iter()
        .filter_map(|&sub| find_named_block(win_body, "windowType", sub).map(|(o, c)| (win_open + 1 + o, win_open + 1 + c)))
        .collect();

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

    let spans = find_if_resolution_blocks_in_scope(text, win_open, win_close);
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
                            (yb - widget_delta).clamp(ya.min(yb), ya.max(yb))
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
                            (yb - widget_delta).clamp(ya.min(yb), ya.max(yb))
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
            ("sort_trader", 164),
            ("sort_income_indicator", 194),
            ("sort_income", 222),
            ("sort_total_power", 282),
            ("sort_current_power", 334),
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

/// Expands `outliner_configuration` height smoothly on tall logical screens.
fn transform_outliner_gui(text: &str, vp: Viewport, bottom_margin: i32) -> String {
    let target_h = (vp.logical_h - bottom_margin - 260).clamp(400, 680);
    if target_h <= 420 {
        return text.to_string();
    }
    let Some((win_o, win_c)) = find_named_block(text, "windowType", "outliner_configuration") else {
        return text.to_string();
    };
    let win_body = &text[win_o + 1..win_c];
    let base = win_o + 1;
    let mut edits = Vec::new();
    push_xy_y_edit(win_body, base, "size", target_h, &mut edits);
    if let Some((o, c)) = find_named_block(win_body, "listboxType", "outliner_configuration_list") {
        push_xy_y_edit(&win_body[o + 1..c], base + o + 1, "size", target_h - 44, &mut edits);
    }
    if let Some((o, c)) = find_named_block(win_body, "guiButtonType", "close_button") {
        push_xy_y_edit(&win_body[o + 1..c], base + o + 1, "position", target_h - 32, &mut edits);
    }
    if !edits.is_empty() {
        log!("responsive_ui: outliner.gui expanded outliner_configuration height to {target_h}px");
    }
    apply_byte_edits(text, edits)
}

/// Prevents MT3's centered `mtui_atlas_window` (`1056×727`) from sliding under
/// the topbar (`y < 110`) when the user picks a high `gui_scale` (`logical_h < 960`).
fn transform_topbar_atlas(text: &str, vp: Viewport) -> String {
    // At CENTER orientation, top edge is `logical_h / 2 + pos_y`.
    // Keep top edge >= 112 when screen is shorter than 952 logical units.
    let min_pos_y = 112 - vp.logical_h / 2;
    if min_pos_y <= -364 {
        return text.to_string();
    }
    let Some((win_o, win_c)) = find_named_block(text, "windowType", "mtui_atlas_window") else {
        return text.to_string();
    };
    let win_body = &text[win_o + 1..win_c];
    let mut edits = Vec::new();
    if push_xy_y_edit(win_body, win_o + 1, "position", min_pos_y, &mut edits) {
        log!("responsive_ui: topbar.gui clamped mtui_atlas_window y -> {min_pos_y} for logical_h={}", vp.logical_h);
    }
    apply_byte_edits(text, edits)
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
        assert!(out.contains("name = \"sort_total_power\" position = { x = 282 y = 1 }"), "{out}");
    }

    #[test]
    fn outliner_and_atlas_transforms_respect_viewport() {
        let outliner = r#"
guiTypes = {
	windowType = {
		name = "outliner_configuration"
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
}
"#;
        let vp1200 = Viewport { logical_w: 2133, logical_h: 1200, scale: 1.2, source: "test" };
        let out = transform_outliner_gui(outliner, vp1200, 24);
        assert!(out.contains("# size = { x = 192 y = 345 }"), "comment must remain intact: {out}");
        assert!(out.contains("size = { x = 205 y = 680 }"), "{out}");
        assert!(out.contains("size = { x = 145 y = 636 }"), "{out}");
        assert!(out.contains("position = { x = 28 y = 648 }"), "{out}");

        let atlas = "guiTypes = { windowType = { name = \"mtui_atlas_window\" position = { x = -528 y = -364 } } }";
        // At 1200 logical height, Atlas fits comfortably below topbar (no change).
        assert_eq!(transform_topbar_atlas(atlas, vp1200), atlas);
        // At 860 logical height, Atlas top would be 66 < 112 -> clamped to -318.
        let vp860 = Viewport { logical_w: 1528, logical_h: 860, scale: 1.67, source: "test" };
        assert!(transform_topbar_atlas(atlas, vp860).contains("y = -318"));
    }
}

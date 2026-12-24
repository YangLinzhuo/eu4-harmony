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
    large_h: u32,
    huge_h: u32,
    bottom_keep: u32,
}

#[derive(Clone, Copy)]
struct DeadZonePanelSpec {
    gui_path: &'static str,
    top_y: i32,
    large_bottom: i32,
    huge_bottom: i32,
    scaling_large_name: Option<(&'static str, i32, i32)>,
    bg_rules: &'static [PanelBgRule],
}

/// Verified MT3 1080..1439 dead-zone panels and their pixel-measured `_large` /
/// `_huge` background textures (smooth list bands verified directly from DDS).
const DEAD_ZONE_PANELS: &[DeadZonePanelSpec] = &[
    DeadZonePanelSpec {
        gui_path: "interface/macrobuildinterface_override.gui",
        top_y: 150,
        large_bottom: 782,
        huge_bottom: 1375,
        scaling_large_name: None,
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_macrobuild_view_bg_large",
            huge_sprite: "GFX_macrobuild_view_bg_huge",
            huge_tex_stem: "gfx/interface/macrobuild_view_bg_huge",
            orig_w: 446,
            large_h: 632,
            huge_h: 1225,
            bottom_keep: 80,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrysubjectsview.gui",
        top_y: 140,
        large_bottom: 883,
        huge_bottom: 1459,
        scaling_large_name: Some(("countrysubjectsview_scaling_large_min_inc", 148, 328)),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_subject_bg_large",
            huge_sprite: "GFX_country_subject_bg_huge",
            huge_tex_stem: "gfx/interface/country_subject_bg_huge",
            orig_w: 576,
            large_h: 743,
            huge_h: 1319,
            bottom_keep: 412,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrydecisionsview.gui",
        top_y: 140,
        large_bottom: 1070,
        huge_bottom: 1400,
        scaling_large_name: Some(("countrydecisionsview_scaling_large_min_inc", 144, 314)),
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_decision_view_bg_large",
            huge_sprite: "GFX_country_decision_view_bg_huge",
            huge_tex_stem: "gfx/interface/country_decision_view_bg_huge",
            orig_w: 576,
            large_h: 940,
            huge_h: 1270,
            bottom_keep: 80,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrydiplomacyview.gui",
        top_y: 140,
        large_bottom: 1058,
        huge_bottom: 1439,
        scaling_large_name: None,
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_diplomacy_view_bg_bottom_large",
            huge_sprite: "GFX_country_diplomacy_view_bg_bottom_huge",
            huge_tex_stem: "gfx/interface/country_diplomacy_view_bg_bottom_huge",
            orig_w: 582,
            large_h: 928,
            huge_h: 1309,
            bottom_keep: 80,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countryreligionview.gui",
        top_y: 140,
        large_bottom: 1080,
        huge_bottom: 1414,
        scaling_large_name: None,
        bg_rules: &[PanelBgRule {
            large_sprite: "GFX_country_religion_view_bg_bottom_large",
            huge_sprite: "GFX_country_religion_view_bg_bottom_huge",
            huge_tex_stem: "gfx/interface/country_religion_view_bg_bottom_huge",
            orig_w: 576,
            large_h: 950,
            huge_h: 1284,
            bottom_keep: 112,
        }],
    },
    DeadZonePanelSpec {
        gui_path: "interface/countrystabilityview.gui",
        top_y: 140,
        large_bottom: 1058,
        huge_bottom: 1424,
        scaling_large_name: None,
        bg_rules: &[
            PanelBgRule {
                large_sprite: "GFX_country_government_view_bg_large",
                huge_sprite: "GFX_country_government_view_bg_huge",
                huge_tex_stem: "gfx/interface/country_government_view_bg_huge",
                orig_w: 610,
                large_h: 928,
                huge_h: 1294,
                bottom_keep: 384,
            },
            PanelBgRule {
                large_sprite: "GFX_rebels_handle_them_bg_large",
                huge_sprite: "GFX_rebels_handle_them_bg_huge",
                huge_tex_stem: "gfx/interface/rebels_handle_them_bg_huge",
                orig_w: 610,
                large_h: 928,
                huge_h: 1294,
                bottom_keep: 384,
            },
        ],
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

fn lerp_i32(a: i32, b: i32, t: f32) -> i32 {
    (a as f32 + (b - a) as f32 * t).round() as i32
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
}

fn find_if_resolution_blocks(text: &str) -> Vec<IfResSpan> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let needle = b"if_resolution";
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        if bytes[i] == b'#' && !in_str {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str && bytes[i..].starts_with(needle) {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after_idx = i + needle.len();
            let next_ok = after_idx >= bytes.len() || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
            if prev_ok && next_ok {
                let mut j = after_idx;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'{' {
                        if let Some(close) = find_matching_brace(text, j) {
                            let body = &text[j + 1..close];
                            out.push(IfResSpan {
                                start: i,
                                open: j,
                                close,
                                min_h: extract_int_in_block(body, "min_height"),
                                max_h: extract_int_in_block(body, "max_height"),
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

/// Interpolates all paired `(max_height = 1439, min_height = 1440)` `if_resolution`
/// blocks in an MT3 panel `.gui` to match the live logical height, and registers
/// exact GPU vertical slices for the panel's `_huge` background texture(s).
fn transform_dead_zone_panel(path: &str, text: &str, spec: DeadZonePanelSpec, vp: Viewport, bottom_margin: i32) -> String {
    let avail_h = vp.logical_h - bottom_margin;
    // Only interpolate inside the dead zone `(large_bottom + 20 .. 1440)`.
    // Below `large_bottom + 20`, `_large` already fits tightly; at `>= 1440`,
    // MT3's native `_huge` activates automatically without intervention.
    if vp.logical_h >= 1440 || avail_h <= spec.large_bottom + 20 || spec.huge_bottom <= spec.large_bottom {
        return text.to_string();
    }
    let t = ((avail_h - spec.large_bottom) as f32 / (spec.huge_bottom - spec.large_bottom) as f32).clamp(0.0, 1.0);
    if t < 0.05 {
        return text.to_string();
    }

    let spans = find_if_resolution_blocks(text);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut bg_swapped = 0usize;
    let mut coords_scaled = 0usize;

    let mut idx = 0;
    while idx + 1 < spans.len() {
        let a = &spans[idx];
        let b = &spans[idx + 1];
        if a.max_h == Some(1439) && b.min_h == Some(1440) && only_whitespace_and_comments(&text[a.close + 1..b.start]) {
            let body_a = &text[a.open + 1..a.close];
            let body_b = &text[b.open + 1..b.close];
            let base_a = a.open + 1;

            if let (Some((ya_s, ya_e, _xa, ya)), Some((_, _, _xb, yb))) = (find_xy_pair(body_a, "size"), find_xy_pair(body_b, "size")) {
                if ya != yb {
                    let ny = lerp_i32(ya, yb, t);
                    edits.push((base_a + ya_s, base_a + ya_e, ny.to_string()));
                    coords_scaled += 1;
                }
            }
            if let (Some((ya_s, ya_e, _xa, ya)), Some((_, _, _xb, yb))) = (find_xy_pair(body_a, "position"), find_xy_pair(body_b, "position")) {
                if ya != yb {
                    let ny = lerp_i32(ya, yb, t);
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
                    let target_h = lerp_i32(rule.large_h as i32, rule.huge_h as i32, t).clamp((rule.bottom_keep + 96) as i32, rule.huge_h as i32) as u32;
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
            idx += 2;
            continue;
        }
        idx += 1;
    }

    if let Some((pos_name, y_large, y_huge)) = spec.scaling_large_name {
        if let Some((ys, ye)) = find_named_block_xy_y(text, "positionType", pos_name, "position") {
            let ny = lerp_i32(y_large, y_huge, t);
            edits.push((ys, ye, ny.to_string()));
            coords_scaled += 1;
        }
    }

    if !edits.is_empty() {
        log!(
            "responsive_ui: {path} expanded for logical_h={} (top_y={}, t={:.2}): {} coord/size rule(s), {} adaptive bg(s)",
            vp.logical_h,
            spec.top_y,
            t,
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

fn find_named_block_xy_y(text: &str, kind: &str, name: &str, prop: &str) -> Option<(usize, usize)> {
    let (open, close) = find_named_block(text, kind, name)?;
    let body = &text[open + 1..close];
    let (ys, ye, _, _) = find_xy_pair(body, prop)?;
    Some((open + 1 + ys, open + 1 + ye))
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
    fn dead_zone_interpolator_scales_paired_if_resolution_and_swaps_bg() {
        let sample = r#"
guiTypes = {
	positionType = {
		name = "countrysubjectsview_scaling_large_min_inc"
		position = { x = 900 y = 148 }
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
		guiButtonType = {
			name = "btn"
			if_resolution = { min_height = 868 max_height = 1439 position = { x = 209 y = 439 } }
			if_resolution = { min_height = 1440 position = { x = 209 y = 865 } }
		}
	}
}
"#;
        let spec = DEAD_ZONE_PANELS.iter().find(|s| s.gui_path.contains("subjects")).copied().unwrap();
        let vp = Viewport { logical_w: 2133, logical_h: 1200, scale: 1.2, source: "test" };
        let out = transform_dead_zone_panel(spec.gui_path, sample, spec, vp, 24);
        assert!(out.contains("spriteType = \"GFX_country_subject_bg_huge\""), "{out}");
        assert!(out.contains("size = { x = 520 y = 451 }") || out.contains("size = { x = 520 y = 452 }"), "{out}");
        assert!(out.contains("position = { x = 209 y = 656 }") || out.contains("position = { x = 209 y = 655 }"), "{out}");
        assert!(out.contains("position = { x = 900 y = 240 }") || out.contains("position = { x = 900 y = 239 }"), "{out}");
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

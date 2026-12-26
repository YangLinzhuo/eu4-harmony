//! Engine-level high-resolution UI texture replacement.
//!
//! Replaces eligible 1× UI textures in `TextureManager` with external 2×/4×
//! mipmapped `.dds` textures from `<game_dir>/eu4-harmony/hd_textures/` and
//! `<user_dir>/eu4-harmony/hd_textures/` without modifying any `.gui` or
//! `.gfx` files:
//! - `TextureEntry::dimensions` and the 1× transparency hit-test mask remain
//!   untouched so every widget's logical layout, 9-slice border, progress bar,
//!   frame strip, and click mask stay identical at any `gui_scale`.
//! - `IDirect3DTexture9::GetLevelDesc(0)` (`0x16d7f30`) is wrapped so any
//!   `CSpriteType` querying an upgraded wrapper still observes the original 1×
//!   logical `(width, height)`.
//! - `ReleaseTexture` (`0x16d8080`, also invoked by `DestroyTexture`
//!   `0x16d80f0` and `reloadtexture`) evicts freed wrappers from our side
//!   tables.
//! - UI sprite shaders (`buttonstate*.shader`, `progress*.shader`,
//!   `maskedflag*.shader`) are spliced in memory via PhysFS to use trilinear
//!   filtering (`MinFilter = "Linear"`, `MagFilter = "Linear"`,
//!   `MipFilter = "Linear"`) so 2× mipmapped assets downsample cleanly at
//!   fractional scales such as `gui_scale = 1.2` on 2K monitors.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::containers::MOST;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{GraphicsContext, GuiScale, GuiScene, TextureManager};
use eu4_harmony_core_native::physfs;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::splice::{Addition, Plan};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D9::*;
use windows_sys::Win32::System::Threading::{EnterCriticalSection, LeaveCriticalSection, CRITICAL_SECTION};

/// `0x16d7f30(wrapper, out[4])`: queries level-0 `(width, height, format, bpp)`
/// via `IDirect3DTexture9::GetLevelDesc(0)`.
const TEXTURE_DESC_FN: usize = 0x16d7f30;
/// `0x16d8080(wrapper)`: releases `*wrapper` (`IDirect3DTexture9*`); also
/// called by `0x16d80f0` (`DestroyTexture`) and `reloadtexture`.
const TEXTURE_RELEASE_FN: usize = 0x16d8080;

type TextureDescFn = unsafe extern "C" fn(usize, *mut u32);
type TextureReleaseFn = unsafe extern "C" fn(usize);

static ORIGINAL_TEXTURE_DESC: Function<TextureDescFn> = Function::new();
static ORIGINAL_TEXTURE_RELEASE: Function<TextureReleaseFn> = Function::new();

/// Allowed UI asset path prefixes (normalized lowercase with `/`).
const ALLOWED_UI_PREFIXES: &[&str] = &["gfx/interface/", "gfx/event_pictures/", "gfx/texticons/", "interface/"];

/// Blacklisted UI/world path fragments that must never be replaced.
/// Includes `minimap` / `menubar_new` / `mapmode_bg` so redesigned 2K UI packs
/// cannot misalign the live minimap render target or bottom-right mapmode chrome.
const BLOCKED_FRAGMENTS: &[&str] = &["spacers/", "gfx/fonts/", "gfx/flags/", "gfx/models/", "gfx/fx/", "map/", "minimap", "menubar_new", "mapmode_bg"];

/// UI sprite shaders whose samplers default to `Point`/`None` in vanilla EU4
/// and are upgraded to `Linear`/`Linear`/`Linear` when an HD pack is active.
/// Excludes `text.shader`, `buttonstate_rendertarget.shader`, `mapname.shader`,
/// and 3D map/terrain shaders.
const UI_SPRITE_SHADERS: &[&str] = &[
    "gfx/FX/buttonstate.shader",
    "gfx/FX/buttonstate_fakebutton.shader",
    "gfx/FX/buttonstate_nodisable.shader",
    "gfx/FX/buttonstate_onlydisable.shader",
    "gfx/FX/buttonstate_nodowneffect.shader",
    "gfx/FX/buttonstate_linear.shader",
    "gfx/FX/button_overlay.shader",
    "gfx/FX/progress.shader",
    "gfx/FX/progress_radial.shader",
    "gfx/FX/maskedflag.shader",
    "gfx/FX/maskedflag_greydown.shader",
];

/// Maximum texture dimension we accept from an external DDS file.
const MAX_HD_DIM: u32 = 16384;
/// Maximum external DDS file size accepted (64 MiB).
const MAX_HD_FILE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivationMode {
    Disabled,
    Auto,
    Forced,
}

#[derive(Default)]
struct PackIndex {
    /// Normalized extensionless stem (`gfx/interface/topbar_bg`) -> `.dds` path.
    by_stem: HashMap<String, PathBuf>,
    pack_count: usize,
    roots_scanned: Vec<PathBuf>,
    mode: Option<ActivationMode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HdEntry {
    d3d_tex: usize,
    orig_w: u32,
    orig_h: u32,
    vram_bytes: u64,
}

/// Specification for vertically slicing a tall fixed-bitmap panel background
/// (`orig_w × orig_h`) down to `orig_w × target_h` on the GPU by preserving
/// both the ornate top header and the ornate bottom `bottom_keep` rows 1:1
/// while removing `orig_h - target_h` rows from the flat middle list band.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdaptiveBgSpec {
    pub orig_w: u32,
    pub orig_h: u32,
    pub target_h: u32,
    pub bottom_keep: u32,
}

static ADAPTIVE_BGS: LazyLock<RwLock<HashMap<String, AdaptiveBgSpec>>> = LazyLock::new(Default::default);
static ADAPTIVE_BG_COUNT: AtomicUsize = AtomicUsize::new(0);
static ADAPTIVE_BG_APPLIED: AtomicU64 = AtomicU64::new(0);
/// `wrapper -> adapted IDirect3DTexture9*` so full-height sliced panel
/// backgrounds are never re-sliced on subsequent `get_texture_desc` calls.
static ADAPTED_BG_WRAPPERS: LazyLock<Mutex<HashMap<usize, usize>>> = LazyLock::new(Default::default);

static PACK_INDEX: LazyLock<RwLock<PackIndex>> = LazyLock::new(Default::default);
static PACK_INDEX_NON_EMPTY: AtomicBool = AtomicBool::new(false);
static SYNC_DIRTY: AtomicBool = AtomicBool::new(false);
static GRAPHICS_CTX: AtomicUsize = AtomicUsize::new(0);

/// `wrapper -> HdEntry` for currently live upgraded textures.
static HD_LOGICAL_SIZES: LazyLock<RwLock<HashMap<usize, HdEntry>>> = LazyLock::new(Default::default);
static HD_ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// `wrapper -> last evaluated IDirect3DTexture9*` so steady-state scans skip
/// already-checked entries in O(1).
static EVALUATED_WRAPPERS: LazyLock<Mutex<HashMap<usize, usize>>> = LazyLock::new(Default::default);

/// Cached `(device_ptr, is_valid_d3d9ex_mt, max_w, max_h)` so device caps are
/// queried once per live device instead of per texture.
static VERIFIED_DEVICE: Mutex<Option<(usize, bool, u32, u32)>> = Mutex::new(None);

static TOTAL_UPGRADED: AtomicU64 = AtomicU64::new(0);
static TOTAL_FAILED: AtomicU64 = AtomicU64::new(0);
static ACTIVE_VRAM_BYTES: AtomicU64 = AtomicU64::new(0);
static SCALE_SKIP_LOGGED: AtomicBool = AtomicBool::new(false);

fn activation_mode(enabled_setting: bool) -> ActivationMode {
    match std::env::var("EU4_HARMONY_HD_TEXTURES") {
        Ok(val) => match val.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "no" => ActivationMode::Disabled,
            "force" | "always" | "2" => ActivationMode::Forced,
            _ => ActivationMode::Auto,
        },
        Err(_) if enabled_setting => ActivationMode::Auto,
        Err(_) => ActivationMode::Disabled,
    }
}

/// Normalizes a game or filesystem relative path to lowercase `/` separators
/// with no leading slashes or duplicate slashes.
fn normalize_rel_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        let c = if ch == '\\' { '/' } else { ch.to_ascii_lowercase() };
        if c == '/' {
            if !prev_slash && !out.is_empty() {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    while out.ends_with('/') {
        out.pop();
    }
    out
}

/// Strips the final file extension (only in the basename, ignoring dots in
/// parent directories).
fn stem_without_extension(normalized: &str) -> &str {
    let file_start = normalized.rfind('/').map_or(0, |i| i + 1);
    match normalized[file_start..].rfind('.') {
        Some(dot) => &normalized[..file_start + dot],
        None => normalized,
    }
}

/// Returns whether a normalized game texture path is eligible for HD UI
/// replacement (under an allowed UI prefix and free of blacklisted segments).
fn is_eligible_ui_path(normalized: &str) -> bool {
    if !ALLOWED_UI_PREFIXES.iter().any(|p| normalized.starts_with(p)) {
        return false;
    }
    !BLOCKED_FRAGMENTS.iter().any(|b| normalized.contains(b))
}

/// Recursively collects `.dds` files under `pack_root` into `by_stem`.
fn scan_pack_dir(pack_root: &Path, cur: &Path, by_stem: &mut HashMap<String, PathBuf>) -> usize {
    let Ok(entries) = fs::read_dir(cur) else {
        return 0;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    let mut added = 0usize;
    for path in paths {
        if path.is_dir() {
            added += scan_pack_dir(pack_root, &path, by_stem);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dds")) {
            let Ok(rel) = path.strip_prefix(pack_root) else {
                continue;
            };
            let normalized = normalize_rel_path(&rel.to_string_lossy());
            if !is_eligible_ui_path(&normalized) {
                continue;
            }
            let stem = stem_without_extension(&normalized).to_string();
            by_stem.insert(stem, path);
            added += 1;
        }
    }
    added
}

/// Scans one `hd_textures` root directory, supporting both flat layout
/// (`<root>/gfx/...`, `<root>/interface/...`) and layered sub-packs sorted
/// lexicographically (`<root>/00_vanilla/`, `<root>/10_mt3/`, `<root>/20_mt3_cn/`).
fn scan_hd_root(root: &Path, by_stem: &mut HashMap<String, PathBuf>) -> usize {
    if !root.is_dir() {
        return 0;
    }
    let mut packs = 0usize;
    // 1. Flat layout (`gfx/` or `interface/` directly under root) at lowest priority.
    let mut flat_hits = 0usize;
    for direct in ["gfx", "interface"] {
        let sub = root.join(direct);
        if sub.is_dir() {
            flat_hits += scan_pack_dir(root, &sub, by_stem);
        }
    }
    if flat_hits > 0 {
        packs += 1;
    }
    // 2. Named sub-packs sorted lexicographically (higher name overrides lower).
    if let Ok(entries) = fs::read_dir(root) {
        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.eq_ignore_ascii_case("gfx") && !n.eq_ignore_ascii_case("interface") && !n.starts_with('.'))
            })
            .collect();
        subdirs.sort();
        for pack_dir in subdirs {
            if scan_pack_dir(&pack_dir, &pack_dir, by_stem) > 0 {
                packs += 1;
            }
        }
    }
    packs
}

fn build_pack_index(roots: &[PathBuf], mode: ActivationMode) -> PackIndex {
    let mut index = PackIndex { mode: Some(mode), ..Default::default() };
    if mode == ActivationMode::Disabled {
        return index;
    }
    for root in roots {
        if root.is_dir() {
            index.roots_scanned.push(root.clone());
            index.pack_count += scan_hd_root(root, &mut index.by_stem);
        }
    }
    index
}

/// Discovers and indexes external HD UI texture packs under
/// `<game_dir>/eu4-harmony/hd_textures` and `<user_dir>/eu4-harmony/hd_textures`.
/// Called once during deferred startup before shader/UI splice planning.
pub fn init(game_dir: &Path, user_dir: &Path, enabled_setting: bool) {
    let mode = activation_mode(enabled_setting);
    let roots = [game_dir.join("eu4-harmony").join("hd_textures"), user_dir.join("eu4-harmony").join("hd_textures")];
    let index = build_pack_index(&roots, mode);
    let count = index.by_stem.len();
    let packs = index.pack_count;
    let non_empty = mode != ActivationMode::Disabled && count > 0;
    *PACK_INDEX.write().unwrap_or_else(|e| e.into_inner()) = index;
    PACK_INDEX_NON_EMPTY.store(non_empty, Ordering::Release);
    if non_empty {
        SYNC_DIRTY.store(true, Ordering::Release);
        log!("hd_textures: indexed {count} HD UI texture(s) from {packs} pack(s) (mode={mode:?})");
    } else if mode == ActivationMode::Disabled {
        log!("hd_textures: disabled by settings or EU4_HARMONY_HD_TEXTURES");
    } else {
        log!("hd_textures: no HD UI texture packs found in {} or {}", roots[0].display(), roots[1].display());
    }
}

/// Startup report summary line when HD UI textures are active or explicitly disabled.
pub fn status_line() -> Option<String> {
    let index = PACK_INDEX.read().unwrap_or_else(|e| e.into_inner());
    match index.mode {
        Some(ActivationMode::Disabled) => Some("HD UI textures: disabled".to_string()),
        Some(mode) if !index.by_stem.is_empty() => {
            Some(format!("HD UI textures: {} indexed from {} pack(s) ({mode:?})", index.by_stem.len(), index.pack_count))
        }
        _ => None,
    }
}

/// Registers UI sprite shader sampler filter splices when an HD pack is active
/// so 2×/4× mipmapped textures sample with trilinear filtering instead of
/// vanilla EU4's `Point` / `MipFilter = "None"`.
pub fn plan(plan: &mut Plan) {
    if !PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) {
        return;
    }
    for &shader in UI_SPRITE_SHADERS {
        plan.add(&physfs::normalize(shader), Addition::Edit { what: "UI sprite linear/mipmap filter", edit: edit_ui_shader_filters });
    }
    log!("hd_textures: planned trilinear sampler filter upgrades for {} UI sprite shader(s)", UI_SPRITE_SHADERS.len());
}

/// Rewrites `MinFilter = "Point"`, `MagFilter = "Point"`, and
/// `MipFilter = "None"` to `"Linear"` in a Paradox `.shader` file.
fn edit_ui_shader_filters(text: &str) -> eu4_harmony_core_base::Result<String> {
    let mut out = String::with_capacity(text.len() + 32);
    for chunk in text.split_inclusive('\n') {
        let trimmed = chunk.trim_start();
        let rewritten = if let Some(replaced) = rewrite_filter_line(chunk, trimmed, "MinFilter", "Point", "Linear") {
            replaced
        } else if let Some(replaced) = rewrite_filter_line(chunk, trimmed, "MagFilter", "Point", "Linear") {
            replaced
        } else if let Some(replaced) = rewrite_filter_line(chunk, trimmed, "MipFilter", "None", "Linear") {
            replaced
        } else {
            chunk.to_string()
        };
        out.push_str(&rewritten);
    }
    Ok(out)
}

fn rewrite_filter_line(line: &str, trimmed: &str, key: &str, from: &str, to: &str) -> Option<String> {
    if !trimmed.starts_with(key) {
        return None;
    }
    let after_key = trimmed[key.len()..].trim_start();
    if !after_key.starts_with('=') {
        return None;
    }
    let target = format!("\"{from}\"");
    let pos = line.find(&target)?;
    let mut out = String::with_capacity(line.len() + to.len());
    out.push_str(&line[..pos]);
    out.push('"');
    out.push_str(to);
    out.push('"');
    out.push_str(&line[pos + target.len()..]);
    Some(out)
}

/// Records the live `CGraphics*` (`GraphicsContext`) observed on `CGraphics::Init`.
pub(crate) fn set_graphics_context(graphics: usize) {
    if graphics != 0 {
        GRAPHICS_CTX.store(graphics, Ordering::Release);
        if PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) {
            SYNC_DIRTY.store(true, Ordering::Release);
        }
    }
}

/// Marks the texture manager dirty so the next main-thread sync checks for
/// newly loaded UI textures.
pub fn mark_dirty() {
    if PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) {
        SYNC_DIRTY.store(true, Ordering::Release);
    }
}

/// Clears cached device validation on D3D9 device reset or shutdown.
/// Upgraded textures live in `D3DPOOL_DEFAULT` on D3D9Ex and are owned by the
/// game's `TextureWrapper`, so no extra COM references are held here.
pub fn on_device_reset() {
    *VERIFIED_DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) {
        SYNC_DIRTY.store(true, Ordering::Release);
    }
}

/// Registers an adaptive vertical background slice for normalized extensionless
/// texture `stem` (for example `"gfx/interface/country_subject_bg_huge"`).
pub fn register_adaptive_bg(stem: &str, spec: AdaptiveBgSpec) {
    if spec.orig_w == 0 || spec.orig_h == 0 || spec.target_h >= spec.orig_h || spec.target_h <= spec.bottom_keep + 64 {
        return;
    }
    let key = stem_without_extension(&normalize_rel_path(stem)).to_string();
    let mut map = ADAPTIVE_BGS.write().unwrap_or_else(|e| e.into_inner());
    map.insert(key, spec);
    ADAPTIVE_BG_COUNT.store(map.len(), Ordering::Release);
}

/// Returns the live logical GUI viewport `(logical_w, logical_h, gui_scale)`
/// once `CGraphics::Init` has initialized the GUI scene.
pub fn live_viewport() -> Option<(i32, i32, f32)> {
    let m = eu4_harmony_core_native::memory()?;
    let scale_obj = GuiScale::current(m).ok()??;
    let scene = GuiScene::from_addr(scale_obj.addr())?;
    let [w, h] = scene.size().read_array(m).ok()?;
    if w < 640 || h < 480 {
        return None;
    }
    let scale = scale_obj
        .across(m)
        .ok()
        .filter(|s| s.is_finite() && *s > 0.25 && *s <= 4.0)
        .or_else(|| {
            GraphicsContext::from_addr(GRAPHICS_CTX.load(Ordering::Acquire))
                .and_then(|ctx| ctx.interface_scale(m).ok())
                .filter(|s| s.is_finite() && *s > 0.25 && *s <= 4.0)
        })
        .unwrap_or(1.0);
    Some((w, h, scale))
}

/// Computes the exact top and bottom source/destination heights for a 2-band
/// vertical GPU `StretchRect`, aligning split coordinates to 4px when `is_dxt`
/// is true so D3D9 compressed-surface rect rules are satisfied.
fn compute_vertical_slice(orig_h: u32, target_h: u32, bottom_keep: u32, is_dxt: bool) -> Option<(u32, u32, u32, u32)> {
    if target_h >= orig_h || target_h <= bottom_keep + 32 || bottom_keep == 0 {
        return None;
    }
    let mut top_h = target_h - bottom_keep;
    let mut src_bot_y = orig_h - bottom_keep;
    if is_dxt {
        top_h &= !3;
        src_bot_y &= !3;
    }
    let bot_h = orig_h.checked_sub(src_bot_y)?;
    let dst_h = top_h.checked_add(bot_h)?;
    if top_h < 32 || bot_h < 16 || dst_h >= orig_h {
        return None;
    }
    Some((top_h, src_bot_y, bot_h, dst_h))
}

/// Logs final HD texture replacement statistics during shutdown.
pub fn log_shutdown_stats() {
    let upgraded = TOTAL_UPGRADED.load(Ordering::Relaxed);
    let failed = TOTAL_FAILED.load(Ordering::Relaxed);
    let active = HD_ACTIVE_COUNT.load(Ordering::Relaxed);
    let adapted = ADAPTIVE_BG_APPLIED.load(Ordering::Relaxed);
    let vram_mib = ACTIVE_VRAM_BYTES.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    if upgraded > 0 || failed > 0 || adapted > 0 {
        log!("hd_textures: session summary: {upgraded} HD upgraded ({active} active, {vram_mib:.1} MiB VRAM, {failed} failed), {adapted} adaptive panel bg(s) sliced");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DdsPixelFormat {
    Dxt1,
    Dxt3,
    Dxt5,
    Bgra32,
    Bgrx32,
    Rgba32,
}

impl DdsPixelFormat {
    fn d3d_format(self) -> D3DFORMAT {
        match self {
            Self::Dxt1 => D3DFMT_DXT1,
            Self::Dxt3 => D3DFMT_DXT3,
            Self::Dxt5 => D3DFMT_DXT5,
            Self::Bgra32 | Self::Bgrx32 | Self::Rgba32 => D3DFMT_A8R8G8B8,
        }
    }

    fn dxt_block_bytes(self) -> Option<usize> {
        match self {
            Self::Dxt1 => Some(8),
            Self::Dxt3 | Self::Dxt5 => Some(16),
            Self::Bgra32 | Self::Bgrx32 | Self::Rgba32 => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DdsMipLevel {
    width: u32,
    height: u32,
    offset: usize,
    size: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct DdsImage {
    width: u32,
    height: u32,
    format: DdsPixelFormat,
    mips: Vec<DdsMipLevel>,
    total_data_bytes: usize,
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

/// Parses a standard DirectDraw Surface (`.dds`) header and validates all mip
/// level byte ranges inside `bytes`.
fn parse_dds(bytes: &[u8]) -> Result<DdsImage, String> {
    const DDS_HEADER_LEN: usize = 128;
    const DDSD_MIPMAPCOUNT: u32 = 0x0002_0000;
    const DDPF_ALPHAPIXELS: u32 = 0x0000_0001;
    const DDPF_FOURCC: u32 = 0x0000_0004;
    const DDPF_RGB: u32 = 0x0000_0040;
    const DDSCAPS2_CUBEMAP: u32 = 0x0000_0200;
    const DDSCAPS2_VOLUME: u32 = 0x0020_0000;

    if bytes.len() < DDS_HEADER_LEN {
        return Err("DDS file shorter than 128-byte header".into());
    }
    if &bytes[0..4] != b"DDS " {
        return Err("invalid DDS magic".into());
    }
    let header_size = read_u32_le(bytes, 4);
    if header_size != 124 {
        return Err(format!("unexpected DDS header size {header_size}"));
    }
    let flags = read_u32_le(bytes, 8);
    let height = read_u32_le(bytes, 12);
    let width = read_u32_le(bytes, 16);
    if width == 0 || height == 0 || width > MAX_HD_DIM || height > MAX_HD_DIM {
        return Err(format!("invalid DDS dimensions {width}x{height}"));
    }
    let raw_mips = if flags & DDSD_MIPMAPCOUNT != 0 { read_u32_le(bytes, 28).max(1) } else { 1 };
    let pf_size = read_u32_le(bytes, 76);
    if pf_size != 32 {
        return Err(format!("unexpected DDS pixel format size {pf_size}"));
    }
    let pf_flags = read_u32_le(bytes, 80);
    let fourcc = &bytes[84..88];
    let rgb_bits = read_u32_le(bytes, 88);
    let r_mask = read_u32_le(bytes, 92);
    let g_mask = read_u32_le(bytes, 96);
    let b_mask = read_u32_le(bytes, 100);
    let a_mask = read_u32_le(bytes, 104);
    let caps2 = read_u32_le(bytes, 112);
    if caps2 & (DDSCAPS2_CUBEMAP | DDSCAPS2_VOLUME) != 0 {
        return Err("cubemap and volume DDS textures are not supported".into());
    }

    let format = if pf_flags & DDPF_FOURCC != 0 {
        match fourcc {
            b"DXT1" => DdsPixelFormat::Dxt1,
            b"DXT3" => DdsPixelFormat::Dxt3,
            b"DXT5" => DdsPixelFormat::Dxt5,
            b"DX10" => return Err("DX10 extended DDS headers are not supported (use DXT1/DXT3/DXT5 or A8R8G8B8)".into()),
            _ => return Err(format!("unsupported DDS FourCC {:?}", String::from_utf8_lossy(fourcc))),
        }
    } else if pf_flags & DDPF_RGB != 0 && rgb_bits == 32 {
        let has_alpha = pf_flags & DDPF_ALPHAPIXELS != 0 && a_mask == 0xff00_0000;
        if r_mask == 0x00ff_0000 && g_mask == 0x0000_ff00 && b_mask == 0x0000_00ff {
            if has_alpha {
                DdsPixelFormat::Bgra32
            } else {
                DdsPixelFormat::Bgrx32
            }
        } else if r_mask == 0x0000_00ff && g_mask == 0x0000_ff00 && b_mask == 0x00ff_0000 && has_alpha {
            DdsPixelFormat::Rgba32
        } else {
            return Err(format!("unsupported 32-bit DDS channel masks R={r_mask:#x} G={g_mask:#x} B={b_mask:#x} A={a_mask:#x}"));
        }
    } else {
        return Err(format!("unsupported DDS pixel format flags={pf_flags:#x} bits={rgb_bits}"));
    };

    if format.dxt_block_bytes().is_some() && (!width.is_multiple_of(4) || !height.is_multiple_of(4)) {
        return Err(format!("DXT texture dimensions {width}x{height} are not multiples of 4"));
    }

    let max_possible_mips = 32 - width.max(height).leading_zeros();
    let mip_count = raw_mips.min(max_possible_mips);
    let mut mips = Vec::with_capacity(mip_count as usize);
    let mut offset = DDS_HEADER_LEN;
    let mut mw = width;
    let mut mh = height;
    for _ in 0..mip_count {
        let level_bytes = match format.dxt_block_bytes() {
            Some(block_bytes) => {
                let bx = (mw as usize).div_ceil(4).max(1);
                let by = (mh as usize).div_ceil(4).max(1);
                bx.checked_mul(by).and_then(|n| n.checked_mul(block_bytes)).ok_or("DDS mip size overflow")?
            }
            None => (mw as usize).checked_mul(mh as usize).and_then(|n| n.checked_mul(4)).ok_or("DDS mip size overflow")?,
        };
        let end = offset.checked_add(level_bytes).ok_or("DDS offset overflow")?;
        if end > bytes.len() {
            return Err(format!("DDS truncated at mip {mw}x{mh}: need {end} bytes, have {}", bytes.len()));
        }
        mips.push(DdsMipLevel { width: mw, height: mh, offset, size: level_bytes });
        offset = end;
        mw = (mw / 2).max(1);
        mh = (mh / 2).max(1);
    }

    Ok(DdsImage { width, height, format, total_data_bytes: offset - DDS_HEADER_LEN, mips })
}

/// Validates that an HD texture's dimensions are either an exact integer
/// multiple (`2×`..=`4×`) or an aspect-ratio-preserving fractional HD upscale
/// (`1.15×`..=`4.0×` on both axes, agreeing within `±5%` aspect ratio, covering
/// native `1.20×`/`1.21×` 2K UI packs such as P2KE without double resampling).
fn is_valid_hd_dimensions(orig_w: u32, orig_h: u32, hd_w: u32, hd_h: u32) -> bool {
    if orig_w == 0 || orig_h == 0 || hd_w <= orig_w || hd_h <= orig_h {
        return false;
    }
    if hd_w.is_multiple_of(orig_w) && hd_h.is_multiple_of(orig_h) {
        let sx = hd_w / orig_w;
        let sy = hd_h / orig_h;
        if sx == sy && (2..=4).contains(&sx) {
            return true;
        }
    }
    let rx = f64::from(hd_w) / f64::from(orig_w);
    let ry = f64::from(hd_h) / f64::from(orig_h);
    if !(1.15..=4.0).contains(&rx) || !(1.15..=4.0).contains(&ry) {
        return false;
    }
    let lhs = u64::from(hd_w) * u64::from(orig_h);
    let rhs = u64::from(hd_h) * u64::from(orig_w);
    lhs.abs_diff(rhs) * 100 <= 5 * lhs.max(rhs)
}

/// Verifies that `raw_device` is a multithreaded `IDirect3DDevice9Ex` and
/// returns its `(max_width, max_height)` caps (cached per device pointer).
fn verify_device(raw_device: usize) -> Result<(IDirect3DDevice9, u32, u32), String> {
    let raw_ptr = raw_device as *mut c_void;
    let device = unsafe { IDirect3DDevice9::from_raw_borrowed(&raw_ptr) }.ok_or("null D3D9 device")?.clone();
    {
        let cache = VERIFIED_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ptr, ok, max_w, max_h)) = *cache {
            if ptr == raw_device {
                return if ok { Ok((device, max_w, max_h)) } else { Err("device is not multithreaded D3D9Ex".into()) };
            }
        }
    }
    let check = (|| -> Result<(u32, u32), String> {
        device.cast::<IDirect3DDevice9Ex>().map_err(|_| "not a Direct3D 9Ex device".to_string())?;
        let mut made = D3DDEVICE_CREATION_PARAMETERS::default();
        unsafe { device.GetCreationParameters(&mut made) }.map_err(|e| format!("GetCreationParameters: {e}"))?;
        if made.BehaviorFlags & D3DCREATE_MULTITHREADED as u32 == 0 {
            return Err("device is not D3DCREATE_MULTITHREADED".into());
        }
        let mut caps = D3DCAPS9::default();
        unsafe { device.GetDeviceCaps(&mut caps) }.map_err(|e| format!("GetDeviceCaps: {e}"))?;
        Ok((caps.MaxTextureWidth.min(MAX_HD_DIM), caps.MaxTextureHeight.min(MAX_HD_DIM)))
    })();
    match check {
        Ok((max_w, max_h)) => {
            *VERIFIED_DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((raw_device, true, max_w, max_h));
            Ok((device, max_w, max_h))
        }
        Err(e) => {
            *VERIFIED_DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((raw_device, false, 0, 0));
            Err(e)
        }
    }
}

/// Uploads a parsed `.dds` image (all mip levels) into a `D3DPOOL_DEFAULT`
/// texture via a short-lived `D3DPOOL_SYSTEMMEM` staging texture + `UpdateTexture`.
fn upload_dds(device: &IDirect3DDevice9, dds: &DdsImage, bytes: &[u8]) -> Result<IDirect3DTexture9, String> {
    let levels = dds.mips.len() as u32;
    let d3d_fmt = dds.format.d3d_format();

    let mut staging: Option<IDirect3DTexture9> = None;
    unsafe { device.CreateTexture(dds.width, dds.height, levels, 0, d3d_fmt, D3DPOOL_SYSTEMMEM, &mut staging, std::ptr::null_mut()) }
        .map_err(|e| format!("CreateTexture(SYSTEMMEM {}x{} mips={levels} {:?}): {e}", dds.width, dds.height, dds.format))?;
    let staging = staging.ok_or("CreateTexture(SYSTEMMEM) returned null")?;

    for (level, mip) in dds.mips.iter().enumerate() {
        let level = level as u32;
        let src = &bytes[mip.offset..mip.offset + mip.size];
        let mut locked = D3DLOCKED_RECT::default();
        unsafe { staging.LockRect(level, &mut locked, std::ptr::null(), 0) }.map_err(|e| format!("LockRect(level {level}): {e}"))?;
        if locked.pBits.is_null() || locked.Pitch <= 0 {
            let _ = unsafe { staging.UnlockRect(level) };
            return Err(format!("LockRect(level {level}) returned invalid buffer/pitch {}", locked.Pitch));
        }
        let pitch = locked.Pitch as usize;
        let dst_base = locked.pBits as *mut u8;

        match dds.format.dxt_block_bytes() {
            Some(block_bytes) => {
                let blocks_x = (mip.width as usize).div_ceil(4).max(1);
                let blocks_y = (mip.height as usize).div_ceil(4).max(1);
                let row_bytes = blocks_x * block_bytes;
                if pitch < row_bytes {
                    let _ = unsafe { staging.UnlockRect(level) };
                    return Err(format!("DXT pitch {pitch} < row bytes {row_bytes}"));
                }
                for row in 0..blocks_y {
                    unsafe {
                        std::ptr::copy_nonoverlapping(src.as_ptr().add(row * row_bytes), dst_base.add(row * pitch), row_bytes);
                    }
                }
            }
            None => {
                let row_bytes = mip.width as usize * 4;
                if pitch < row_bytes {
                    let _ = unsafe { staging.UnlockRect(level) };
                    return Err(format!("RGBA pitch {pitch} < row bytes {row_bytes}"));
                }
                for row in 0..mip.height as usize {
                    let src_row = &src[row * row_bytes..(row + 1) * row_bytes];
                    let dst_row = unsafe { std::slice::from_raw_parts_mut(dst_base.add(row * pitch), row_bytes) };
                    match dds.format {
                        DdsPixelFormat::Bgra32 => dst_row.copy_from_slice(src_row),
                        DdsPixelFormat::Bgrx32 => {
                            for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
                                dst_px[0] = src_px[0];
                                dst_px[1] = src_px[1];
                                dst_px[2] = src_px[2];
                                dst_px[3] = 0xff;
                            }
                        }
                        DdsPixelFormat::Rgba32 => {
                            for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
                                dst_px[0] = src_px[2];
                                dst_px[1] = src_px[1];
                                dst_px[2] = src_px[0];
                                dst_px[3] = src_px[3];
                            }
                        }
                        DdsPixelFormat::Dxt1 | DdsPixelFormat::Dxt3 | DdsPixelFormat::Dxt5 => unreachable!(),
                    }
                }
            }
        }
        unsafe { staging.UnlockRect(level) }.map_err(|e| format!("UnlockRect(level {level}): {e}"))?;
    }

    let mut target: Option<IDirect3DTexture9> = None;
    unsafe { device.CreateTexture(dds.width, dds.height, levels, 0, d3d_fmt, D3DPOOL_DEFAULT, &mut target, std::ptr::null_mut()) }
        .map_err(|e| format!("CreateTexture(DEFAULT {}x{} mips={levels} {:?}): {e}", dds.width, dds.height, dds.format))?;
    let target = target.ok_or("CreateTexture(DEFAULT) returned null")?;

    unsafe { device.UpdateTexture(&staging, &target) }.map_err(|e| format!("UpdateTexture: {e}"))?;
    Ok(target)
}

/// RAII guard for `*TextureManager::LOCK` (`CRITICAL_SECTION*`).
struct TextureManagerLockGuard(*mut CRITICAL_SECTION);

impl TextureManagerLockGuard {
    fn acquire(m: &Memory) -> Option<Self> {
        let cs_addr = m.ptr(m.at(TextureManager::LOCK)).ok()?;
        if cs_addr == 0 {
            return None;
        }
        let cs = cs_addr as *mut CRITICAL_SECTION;
        unsafe { EnterCriticalSection(cs) };
        Some(Self(cs))
    }
}

impl Drop for TextureManagerLockGuard {
    fn drop(&mut self) {
        unsafe { LeaveCriticalSection(self.0) };
    }
}

struct UpgradeCandidate {
    slot: usize,
    wrapper: usize,
    orig_d3d_tex: usize,
    orig_w: u32,
    orig_h: u32,
    name: String,
    hd_path: PathBuf,
}

struct ReadySwap {
    slot: usize,
    wrapper: usize,
    orig_d3d_tex: usize,
    orig_w: u32,
    orig_h: u32,
    hd_tex: IDirect3DTexture9,
    vram_bytes: u64,
}

fn lookup_logical_size(wrapper: usize, d3d_tex: usize) -> Option<(u32, u32)> {
    let map = HD_LOGICAL_SIZES.read().unwrap_or_else(|e| e.into_inner());
    map.get(&wrapper).filter(|e| e.d3d_tex == d3d_tex).map(|e| (e.orig_w, e.orig_h))
}

/// Scans `TextureManager::entries` for newly loaded UI textures matching the
/// indexed HD pack, uploads their 2×/4× DDS replacements on D3D9Ex, and swaps
/// `*wrapper` in place while keeping 1× logical dimensions and hit-test masks.
///
/// Must be called on the OS main thread outside an active `BeginScene..EndScene`.
pub fn sync_pending() {
    if !PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) || !SYNC_DIRTY.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(m) = eu4_harmony_core_native::memory() else {
        return;
    };
    let Some(ctx) = GraphicsContext::from_addr(GRAPHICS_CTX.load(Ordering::Acquire)) else {
        SYNC_DIRTY.store(true, Ordering::Release);
        return;
    };
    let mode = PACK_INDEX.read().unwrap_or_else(|e| e.into_inner()).mode.unwrap_or(ActivationMode::Disabled);
    if mode == ActivationMode::Disabled {
        return;
    }
    let scale = ctx.interface_scale(m).unwrap_or(1.0);
    if mode == ActivationMode::Auto && (!scale.is_finite() || scale <= 1.0) {
        if !SCALE_SKIP_LOGGED.swap(true, Ordering::Relaxed) {
            log!("hd_textures: gui_scale is {scale:.2} (<= 1.0); skipping HD swaps (set EU4_HARMONY_HD_TEXTURES=force to supersample at 1.0)");
        }
        return;
    }
    let Ok(Some(manager)) = ctx.texture_manager(m) else {
        return;
    };
    let Ok(Some(renderer)) = manager.renderer(m) else {
        return;
    };
    let Ok(raw_device) = renderer.device(m) else {
        return;
    };
    if raw_device == 0 {
        return;
    }

    // Phase A: briefly lock TextureManager and collect newly loaded UI candidates.
    let mut candidates = Vec::new();
    {
        let Some(_cs) = TextureManagerLockGuard::acquire(m) else {
            return;
        };
        let entries = manager.entries();
        let Ok(count) = entries.len(m, MOST) else {
            return;
        };
        let index = PACK_INDEX.read().unwrap_or_else(|e| e.into_inner());
        let mut evaluated = EVALUATED_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner());
        for slot in 0..count {
            let Ok(Some(entry)) = entries.get(m, slot, MOST) else {
                continue;
            };
            let Ok(wrapper) = entry.wrapper(m) else {
                continue;
            };
            if wrapper == 0 {
                continue;
            }
            let Ok(d3d_tex) = m.ptr(wrapper) else {
                continue;
            };
            if d3d_tex == 0 || evaluated.get(&wrapper).copied() == Some(d3d_tex) {
                continue;
            }
            if !entry.loaded(m).unwrap_or(false) {
                continue;
            }
            let Ok(name_bytes) = entry.name().read(m) else {
                evaluated.insert(wrapper, d3d_tex);
                continue;
            };
            let raw_name = String::from_utf8_lossy(&name_bytes);
            let normalized = normalize_rel_path(&raw_name);
            if !is_eligible_ui_path(&normalized) {
                evaluated.insert(wrapper, d3d_tex);
                continue;
            }
            let stem = stem_without_extension(&normalized);
            if ADAPTIVE_BG_COUNT.load(Ordering::Acquire) > 0 && ADAPTIVE_BGS.read().unwrap_or_else(|e| e.into_inner()).contains_key(stem) {
                evaluated.insert(wrapper, d3d_tex);
                continue;
            }
            let Some(hd_path) = index.by_stem.get(stem).cloned() else {
                evaluated.insert(wrapper, d3d_tex);
                continue;
            };
            let Ok([orig_w, orig_h]) = entry.dimensions().read_array(m) else {
                continue;
            };
            if orig_w == 0 || orig_h == 0 {
                continue;
            }
            // Mark evaluated now so a malformed/mismatched file is not retried every frame.
            evaluated.insert(wrapper, d3d_tex);
            candidates.push(UpgradeCandidate { slot, wrapper, orig_d3d_tex: d3d_tex, orig_w, orig_h, name: normalized, hd_path });
        }
    }

    if candidates.is_empty() {
        return;
    }

    // Phase B: read DDS files and upload to D3D9Ex outside TextureManager lock.
    let (device, max_w, max_h) = match verify_device(raw_device) {
        Ok(v) => v,
        Err(e) => {
            log_once!("hd_textures: D3D9Ex check failed; keeping 1x UI textures: {e}");
            return;
        }
    };

    let mut ready = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let bytes = match fs::read(&cand.hd_path) {
            Ok(b) if b.len() <= MAX_HD_FILE_BYTES => b,
            Ok(b) => {
                TOTAL_FAILED.fetch_add(1, Ordering::Relaxed);
                log!("hd_textures: skipping {} (file size {} exceeds 64 MiB limit)", cand.hd_path.display(), b.len());
                continue;
            }
            Err(e) => {
                TOTAL_FAILED.fetch_add(1, Ordering::Relaxed);
                log!("hd_textures: failed reading {}: {e}", cand.hd_path.display());
                continue;
            }
        };
        let dds = match parse_dds(&bytes) {
            Ok(d) => d,
            Err(e) => {
                TOTAL_FAILED.fetch_add(1, Ordering::Relaxed);
                log!("hd_textures: invalid DDS {}: {e}", cand.hd_path.display());
                continue;
            }
        };
        if !is_valid_hd_dimensions(cand.orig_w, cand.orig_h, dds.width, dds.height) {
            TOTAL_FAILED.fetch_add(1, Ordering::Relaxed);
            log!(
                "hd_textures: dimension mismatch for {} (orig {}x{}, hd {}x{} is not aspect-preserving 1.15x..4x); skipping",
                cand.name,
                cand.orig_w,
                cand.orig_h,
                dds.width,
                dds.height
            );
            continue;
        }
        if dds.width > max_w || dds.height > max_h {
            TOTAL_FAILED.fetch_add(1, Ordering::Relaxed);
            log!("hd_textures: {} ({}x{}) exceeds device max texture size {}x{}; skipping", cand.name, dds.width, dds.height, max_w, max_h);
            continue;
        }
        match upload_dds(&device, &dds, &bytes) {
            Ok(hd_tex) => {
                ready.push(ReadySwap {
                    slot: cand.slot,
                    wrapper: cand.wrapper,
                    orig_d3d_tex: cand.orig_d3d_tex,
                    orig_w: cand.orig_w,
                    orig_h: cand.orig_h,
                    hd_tex,
                    vram_bytes: dds.total_data_bytes as u64,
                });
            }
            Err(e) => {
                TOTAL_FAILED.fetch_add(1, Ordering::Relaxed);
                log!("hd_textures: D3D9 upload failed for {}: {e}", cand.name);
            }
        }
    }

    if ready.is_empty() {
        return;
    }

    // Phase C: briefly re-acquire TextureManager lock, re-validate each entry,
    // record logical size BEFORE swapping `*wrapper`, and collect old 1x handles.
    let mut old_textures: Vec<*mut c_void> = Vec::with_capacity(ready.len());
    let mut swapped_now = 0usize;
    {
        let Some(_cs) = TextureManagerLockGuard::acquire(m) else {
            return;
        };
        let entries = manager.entries();
        let mut logical = HD_LOGICAL_SIZES.write().unwrap_or_else(|e| e.into_inner());
        let mut evaluated = EVALUATED_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner());
        for swap in ready {
            let still_live = entries.get(m, swap.slot, MOST).ok().flatten().and_then(|e| e.wrapper(m).ok()).is_some_and(|w| w == swap.wrapper)
                && m.ptr(swap.wrapper).ok() == Some(swap.orig_d3d_tex);
            if !still_live {
                continue;
            }
            let hd_raw = swap.hd_tex.into_raw();
            let hd_addr = hd_raw as usize;
            if let Some(prev) =
                logical.insert(swap.wrapper, HdEntry { d3d_tex: hd_addr, orig_w: swap.orig_w, orig_h: swap.orig_h, vram_bytes: swap.vram_bytes })
            {
                ACTIVE_VRAM_BYTES.fetch_sub(prev.vram_bytes, Ordering::Relaxed);
            }
            ACTIVE_VRAM_BYTES.fetch_add(swap.vram_bytes, Ordering::Relaxed);
            HD_ACTIVE_COUNT.store(logical.len(), Ordering::Release);
            unsafe { *(swap.wrapper as *mut *mut c_void) = hd_raw };
            evaluated.insert(swap.wrapper, hd_addr);
            old_textures.push(swap.orig_d3d_tex as *mut c_void);
            swapped_now += 1;
        }
    }

    // Phase D: release superseded 1x IDirect3DTexture9 handles outside locks.
    for old in old_textures {
        if !old.is_null() {
            unsafe { drop(IDirect3DTexture9::from_raw(old)) };
        }
    }
    if swapped_now > 0 {
        let total = TOTAL_UPGRADED.fetch_add(swapped_now as u64, Ordering::Relaxed) + swapped_now as u64;
        let active = HD_ACTIVE_COUNT.load(Ordering::Relaxed);
        let vram_mib = ACTIVE_VRAM_BYTES.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
        log!("hd_textures: upgraded +{swapped_now} UI texture(s) ({active} active, {total} total, {vram_mib:.1} MiB VRAM, gui_scale={scale:.2})");
    }
}

fn dims_match_adaptive_spec(w: u32, h: u32, spec: AdaptiveBgSpec) -> bool {
    let w_ok = w == spec.orig_w || w == spec.orig_w.next_multiple_of(4);
    let h_ok = h == spec.orig_h || h == spec.orig_h.next_multiple_of(4);
    w_ok && h_ok
}

fn has_adaptive_bg_size(w: u32, h: u32) -> bool {
    let map = ADAPTIVE_BGS.read().unwrap_or_else(|e| e.into_inner());
    map.values().any(|&s| dims_match_adaptive_spec(w, h, s))
}

/// Attempts to vertically crop a registered `_huge` panel background texture
/// in place on the GPU via two 1:1 `StretchRect` copies onto a same-size
/// `w × h` render target (keeping ornate top and bottom borders at exact 1:1
/// pixels inside `0..dst_h`, and clearing the unused `dst_h..h` tail to
/// transparent black so EU4's fixed `w × h` sprite quad never stretches it).
fn try_apply_adaptive_bg(wrapper: usize, w: u32, h: u32) -> bool {
    let cur_d3d_tex = unsafe { *(wrapper as *const usize) };
    if cur_d3d_tex == 0 {
        return false;
    }
    if ADAPTED_BG_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner()).get(&wrapper).copied() == Some(cur_d3d_tex) {
        return false;
    }
    let Some(m) = eu4_harmony_core_native::memory() else {
        return false;
    };
    let Some(ctx) = GraphicsContext::from_addr(GRAPHICS_CTX.load(Ordering::Acquire)) else {
        return false;
    };
    let Ok(Some(manager)) = ctx.texture_manager(m) else {
        return false;
    };
    let Ok(Some(renderer)) = manager.renderer(m) else {
        return false;
    };
    let Ok(raw_device) = renderer.device(m) else {
        return false;
    };
    if raw_device == 0 {
        return false;
    }

    // Reentrantly lock TextureManager (safe on Windows CRITICAL_SECTION even if
    // the current thread already holds it) and find `wrapper`'s entry.
    let found = {
        let Some(_cs) = TextureManagerLockGuard::acquire(m) else {
            return false;
        };
        let entries = manager.entries();
        let Ok(count) = entries.len(m, MOST) else {
            return false;
        };
        let specs = ADAPTIVE_BGS.read().unwrap_or_else(|e| e.into_inner());
        let mut matched = None;
        for slot in 0..count {
            let Ok(Some(entry)) = entries.get(m, slot, MOST) else {
                continue;
            };
            if entry.wrapper(m).ok() != Some(wrapper) {
                continue;
            }
            let Ok(name_bytes) = entry.name().read(m) else {
                break;
            };
            let stem = stem_without_extension(&normalize_rel_path(&String::from_utf8_lossy(&name_bytes))).to_string();
            if let Some(&spec) = specs.get(&stem).filter(|&&s| dims_match_adaptive_spec(w, h, s)) {
                if let Ok(orig_tex) = m.ptr(wrapper) {
                    if orig_tex != 0 {
                        matched = Some((slot, orig_tex, stem, spec));
                    }
                }
            }
            break;
        }
        matched
    };

    let Some((slot, orig_tex_addr, stem, spec)) = found else {
        return false;
    };

    let Ok((device, max_w, max_h)) = verify_device(raw_device) else {
        return false;
    };
    if w > max_w || h > max_h {
        return false;
    }
    let mut caps = D3DCAPS9::default();
    if unsafe { device.GetDeviceCaps(&mut caps) }.is_err() || (caps.DevCaps2 & D3DDEVCAPS2_CAN_STRETCHRECT_FROM_TEXTURES as u32 == 0) {
        return false;
    }

    let raw_src = orig_tex_addr as *mut c_void;
    let Some(src_tex) = (unsafe { IDirect3DTexture9::from_raw_borrowed(&raw_src) }).cloned() else {
        return false;
    };
    let Ok(src_surf) = (unsafe { src_tex.GetSurfaceLevel(0) }) else {
        return false;
    };
    let mut src_desc = D3DSURFACE_DESC::default();
    if unsafe { src_surf.GetDesc(&mut src_desc) }.is_err() {
        return false;
    }
    let is_dxt = matches!(src_desc.Format, D3DFMT_DXT1 | D3DFMT_DXT2 | D3DFMT_DXT3 | D3DFMT_DXT4 | D3DFMT_DXT5);
    if is_dxt {
        // D3D9 `StretchRect` rejects DXTn -> A8R8G8B8 render-target copies
        // (`D3DERR_INVALIDCALL`); only uncompressed panel backgrounds use GPU slicing.
        return false;
    }
    let Some((top_h, src_bot_y, bot_h, dst_h)) = compute_vertical_slice(h, spec.target_h, spec.bottom_keep, false) else {
        return false;
    };

    // Keep the texture's full original `(w, h)` canvas so EU4's `CSpriteType`
    // quad renders `0..dst_h` at exact 1:1 scale without stretching it back to
    // `h`, while rows `dst_h..h` remain transparent (`0x00000000`).
    let mut dst_tex: Option<IDirect3DTexture9> = None;
    if let Err(e) = unsafe { device.CreateTexture(w, h, 1, D3DUSAGE_RENDERTARGET as u32, D3DFMT_A8R8G8B8, D3DPOOL_DEFAULT, &mut dst_tex, std::ptr::null_mut()) }
    {
        log!("hd_textures: adaptive bg CreateTexture({w}x{h}) failed for {stem}: {e}");
        return false;
    }
    let Some(dst_tex) = dst_tex else {
        return false;
    };
    let Ok(dst_surf) = (unsafe { dst_tex.GetSurfaceLevel(0) }) else {
        return false;
    };
    if let Err(e) = unsafe { device.ColorFill(&dst_surf, std::ptr::null(), 0) } {
        log!("hd_textures: adaptive bg ColorFill failed for {stem}: {e}");
        return false;
    }
    let top_rect = RECT { left: 0, top: 0, right: w as i32, bottom: top_h as i32 };
    let bot_src_rect = RECT { left: 0, top: src_bot_y as i32, right: w as i32, bottom: h as i32 };
    let bot_dst_rect = RECT { left: 0, top: top_h as i32, right: w as i32, bottom: (top_h + bot_h) as i32 };
    if let Err(e) = unsafe { device.StretchRect(&src_surf, &top_rect, &dst_surf, &top_rect, D3DTEXF_NONE) } {
        log!("hd_textures: adaptive bg StretchRect(top) failed for {stem} ({:?}): {e}", src_desc.Format);
        return false;
    }
    if let Err(e) = unsafe { device.StretchRect(&src_surf, &bot_src_rect, &dst_surf, &bot_dst_rect, D3DTEXF_NONE) } {
        log!("hd_textures: adaptive bg StretchRect(bottom) failed for {stem} ({:?}): {e}", src_desc.Format);
        return false;
    }
    drop(dst_surf);
    drop(src_surf);
    drop(src_tex);

    let old_to_release = {
        let Some(_cs) = TextureManagerLockGuard::acquire(m) else {
            return false;
        };
        let entries = manager.entries();
        let still_live =
            entries.get(m, slot, MOST).ok().flatten().and_then(|e| e.wrapper(m).ok()) == Some(wrapper) && m.ptr(wrapper).ok() == Some(orig_tex_addr);
        if !still_live {
            return false;
        }
        let new_raw = dst_tex.into_raw();
        unsafe { *(wrapper as *mut *mut c_void) = new_raw };
        ADAPTED_BG_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner()).insert(wrapper, new_raw as usize);
        EVALUATED_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner()).insert(wrapper, new_raw as usize);
        orig_tex_addr as *mut c_void
    };

    if !old_to_release.is_null() {
        unsafe { drop(IDirect3DTexture9::from_raw(old_to_release)) };
    }
    ADAPTIVE_BG_APPLIED.fetch_add(1, Ordering::Relaxed);
    log!("hd_textures: adapted panel bg {stem} {w}x{h} -> visible {w}x{dst_h} (top={top_h}, bot={bot_h}, transparent_tail={})", h.saturating_sub(dst_h));
    true
}

#[called_by_game]
unsafe extern "C" fn get_texture_desc(wrapper: usize, out: *mut u32) {
    unsafe { ORIGINAL_TEXTURE_DESC.get()(wrapper, out) };
    if wrapper == 0 || out.is_null() {
        return;
    }
    if HD_ACTIVE_COUNT.load(Ordering::Acquire) > 0 {
        let d3d_tex = unsafe { *(wrapper as *const usize) };
        if let Some((orig_w, orig_h)) = lookup_logical_size(wrapper, d3d_tex) {
            unsafe {
                *out = orig_w;
                *out.add(1) = orig_h;
            }
            return;
        }
    }
    if ADAPTIVE_BG_COUNT.load(Ordering::Acquire) > 0 {
        let (w, h) = unsafe { (*out, *out.add(1)) };
        if w > 0 && h > 0 && has_adaptive_bg_size(w, h) && try_apply_adaptive_bg(wrapper, w, h) {
            return;
        }
    }
    if PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) {
        SYNC_DIRTY.store(true, Ordering::Release);
    }
}

#[called_by_game]
unsafe extern "C" fn release_texture(wrapper: usize) {
    if wrapper != 0 {
        if HD_ACTIVE_COUNT.load(Ordering::Acquire) > 0 {
            let mut logical = HD_LOGICAL_SIZES.write().unwrap_or_else(|e| e.into_inner());
            if let Some(removed) = logical.remove(&wrapper) {
                ACTIVE_VRAM_BYTES.fetch_sub(removed.vram_bytes, Ordering::Relaxed);
                HD_ACTIVE_COUNT.store(logical.len(), Ordering::Release);
            }
        }
        if ADAPTIVE_BG_COUNT.load(Ordering::Acquire) > 0 {
            ADAPTED_BG_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&wrapper);
        }
        if PACK_INDEX_NON_EMPTY.load(Ordering::Acquire) {
            EVALUATED_WRAPPERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&wrapper);
            SYNC_DIRTY.store(true, Ordering::Release);
        }
    }
    unsafe { ORIGINAL_TEXTURE_RELEASE.get()(wrapper) };
}

pub fn points() -> Vec<Point> {
    vec![
        Point::replace(
            TEXTURE_DESC_FN,
            "48 85 c9 0f 84 38 01 00 00 53 48 83 ec 40 48 8b 09",
            "a texture's dimensions and format",
            get_texture_desc as TextureDescFn,
            &ORIGINAL_TEXTURE_DESC,
        ),
        Point::replace(
            TEXTURE_RELEASE_FN,
            "48 85 c9 74 63 53 48 83 ec 20 48 8b d9 48 89 7c 24 30",
            "a texture's Direct3D interfaces released",
            release_texture as TextureReleaseFn,
            &ORIGINAL_TEXTURE_RELEASE,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dds(width: u32, height: u32, mips: u32, fourcc: Option<&[u8; 4]>, bgra: bool, rgba: bool) -> Vec<u8> {
        let mut buf = vec![0u8; 128];
        buf[0..4].copy_from_slice(b"DDS ");
        buf[4..8].copy_from_slice(&124u32.to_le_bytes());
        let flags: u32 = 0x1 | 0x2 | 0x4 | 0x1000 | if mips > 1 { 0x0002_0000 } else { 0 };
        buf[8..12].copy_from_slice(&flags.to_le_bytes());
        buf[12..16].copy_from_slice(&height.to_le_bytes());
        buf[16..20].copy_from_slice(&width.to_le_bytes());
        buf[28..32].copy_from_slice(&mips.to_le_bytes());
        buf[76..80].copy_from_slice(&32u32.to_le_bytes());
        if let Some(cc) = fourcc {
            buf[80..84].copy_from_slice(&4u32.to_le_bytes());
            buf[84..88].copy_from_slice(cc);
        } else if bgra || rgba {
            buf[80..84].copy_from_slice(&0x41u32.to_le_bytes());
            buf[88..92].copy_from_slice(&32u32.to_le_bytes());
            if bgra {
                buf[92..96].copy_from_slice(&0x00ff_0000u32.to_le_bytes());
                buf[96..100].copy_from_slice(&0x0000_ff00u32.to_le_bytes());
                buf[100..104].copy_from_slice(&0x0000_00ffu32.to_le_bytes());
                buf[104..108].copy_from_slice(&0xff00_0000u32.to_le_bytes());
            } else {
                buf[92..96].copy_from_slice(&0x0000_00ffu32.to_le_bytes());
                buf[96..100].copy_from_slice(&0x0000_ff00u32.to_le_bytes());
                buf[100..104].copy_from_slice(&0x00ff_0000u32.to_le_bytes());
                buf[104..108].copy_from_slice(&0xff00_0000u32.to_le_bytes());
            }
        }
        let mut mw = width;
        let mut mh = height;
        for _ in 0..mips.max(1) {
            let sz = match fourcc {
                Some(b"DXT1") => (mw as usize).div_ceil(4).max(1) * (mh as usize).div_ceil(4).max(1) * 8,
                Some(b"DXT3") | Some(b"DXT5") => (mw as usize).div_ceil(4).max(1) * (mh as usize).div_ceil(4).max(1) * 16,
                _ => mw as usize * mh as usize * 4,
            };
            buf.resize(buf.len() + sz, 0xab);
            mw = (mw / 2).max(1);
            mh = (mh / 2).max(1);
        }
        buf
    }

    #[test]
    fn path_normalization_filtering_and_stem_matching() {
        assert_eq!(normalize_rel_path(r"\\GFX\\Interface//Topbar_BG.TGA"), "gfx/interface/topbar_bg.tga");
        assert_eq!(stem_without_extension("gfx/interface/v1.37/icon.png"), "gfx/interface/v1.37/icon");
        assert!(is_eligible_ui_path("gfx/interface/topbar_bg.dds"));
        assert!(is_eligible_ui_path("interface/localisation/modifiers/mod_header.dds"));
        assert!(is_eligible_ui_path("gfx/event_pictures/event_test.dds"));
        assert!(!is_eligible_ui_path("gfx/interface/spacers/10px.dds"));
        assert!(!is_eligible_ui_path("gfx/fonts/vic_18.dds"));
        assert!(!is_eligible_ui_path("gfx/flags/fra.tga"));
        assert!(!is_eligible_ui_path("gfx/interface/minimap_bg.dds"));
        assert!(!is_eligible_ui_path("gfx/interface/ni_bg/ni_minimap_bg.dds"));
        assert!(!is_eligible_ui_path("map/provinces.bmp"));
    }

    #[test]
    fn parse_dds_handles_dxt5_bgra_rgba_mips_and_rejects_truncated() {
        let dxt5 = make_dds(128, 64, 4, Some(b"DXT5"), false, false);
        let parsed = parse_dds(&dxt5).unwrap();
        assert_eq!((parsed.width, parsed.height, parsed.format, parsed.mips.len()), (128, 64, DdsPixelFormat::Dxt5, 4));
        assert_eq!(parsed.mips[0].size, 32 * 16 * 16);
        assert_eq!(parsed.mips[1].size, 16 * 8 * 16);
        assert_eq!(parsed.mips[2].size, 8 * 4 * 16);
        assert_eq!(parsed.mips[3].size, 4 * 2 * 16);

        let bgra = make_dds(34, 22, 2, None, true, false);
        let parsed_bgra = parse_dds(&bgra).unwrap();
        assert_eq!((parsed_bgra.width, parsed_bgra.height, parsed_bgra.format, parsed_bgra.mips.len()), (34, 22, DdsPixelFormat::Bgra32, 2));
        assert_eq!(parsed_bgra.mips[0].size, 34 * 22 * 4);
        assert_eq!(parsed_bgra.mips[1].size, 17 * 11 * 4);

        let rgba = make_dds(16, 16, 1, None, false, true);
        assert_eq!(parse_dds(&rgba).unwrap().format, DdsPixelFormat::Rgba32);

        // Truncated payload and non-multiple-of-4 DXT textures must be rejected cleanly.
        assert!(parse_dds(&dxt5[..dxt5.len() - 1]).is_err());
        assert!(parse_dds(&make_dds(75, 72, 1, Some(b"DXT5"), false, false)).is_err());
        assert!(parse_dds(b"NOTDDS").is_err());
    }

    #[test]
    fn hd_dimension_validation_accepts_integer_and_aspect_preserving_p2ke_scales() {
        assert!(is_valid_hd_dimensions(100, 50, 200, 100));
        assert!(is_valid_hd_dimensions(100, 50, 400, 200));
        // Native 1.21x P2KE textures (e.g. 508x727 -> 614x879, 21x21 -> 25x25).
        assert!(is_valid_hd_dimensions(508, 727, 614, 879));
        assert!(is_valid_hd_dimensions(21, 21, 25, 25));
        // Reject 1x, >4x, and aspect-mismatched panel backgrounds.
        assert!(!is_valid_hd_dimensions(100, 50, 100, 50));
        assert!(!is_valid_hd_dimensions(100, 50, 500, 250));
        assert!(!is_valid_hd_dimensions(576, 1319, 692, 1114));
        assert!(!is_valid_hd_dimensions(1476, 108, 2690, 210));
    }

    #[test]
    fn shader_filter_splice_upgrades_point_and_none_to_linear() {
        let src = "\t\tMapTexture = \n\t\t{\n\t\t\tAddressV = \"Clamp\"\n\t\t\tMagFilter = \"Point\"\n\t\t\tMipFilter = \"None\"\n\t\t\tMinFilter = \"Point\"\n\t\t}\n";
        let out = edit_ui_shader_filters(src).unwrap();
        assert!(out.contains("MagFilter = \"Linear\""), "{out}");
        assert!(out.contains("MinFilter = \"Linear\""), "{out}");
        assert!(out.contains("MipFilter = \"Linear\""), "{out}");
        assert!(out.contains("AddressV = \"Clamp\""), "{out}");
    }

    #[test]
    fn layered_pack_index_resolves_priority_and_filters_spacers() {
        let tmp = std::env::temp_dir().join(format!("eu4harmony-hd-tex-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let p0 = tmp.join("00_vanilla/gfx/interface");
        let p1 = tmp.join("10_mt3/gfx/interface");
        let sp = tmp.join("10_mt3/gfx/interface/spacers");
        fs::create_dir_all(&p0).unwrap();
        fs::create_dir_all(&p1).unwrap();
        fs::create_dir_all(&sp).unwrap();
        fs::write(p0.join("topbar_bg.dds"), b"v0").unwrap();
        fs::write(p0.join("only_vanilla.dds"), b"v0").unwrap();
        fs::write(p1.join("topbar_bg.dds"), b"v1").unwrap();
        fs::write(sp.join("10px.dds"), b"skip").unwrap();

        let idx = build_pack_index(&[tmp.clone()], ActivationMode::Auto);
        assert_eq!(idx.pack_count, 2);
        assert_eq!(idx.by_stem.len(), 2);
        assert_eq!(idx.by_stem.get("gfx/interface/topbar_bg"), Some(&p1.join("topbar_bg.dds")));
        assert_eq!(idx.by_stem.get("gfx/interface/only_vanilla"), Some(&p0.join("only_vanilla.dds")));
        assert!(!idx.by_stem.contains_key("gfx/interface/spacers/10px"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn vertical_slice_preserves_borders_and_aligns_dxt_blocks() {
        // Uncompressed A8R8G8B8: exact pixel cut.
        assert_eq!(compute_vertical_slice(1319, 1036, 412, false), Some((624, 907, 412, 1036)));
        // Compressed DXT5: top_h and src_bot_y aligned to multiples of 4.
        let (top_h, src_bot_y, bot_h, dst_h) = compute_vertical_slice(1294, 1046, 384, true).unwrap();
        assert_eq!(top_h % 4, 0);
        assert_eq!(src_bot_y % 4, 0);
        assert_eq!(top_h + bot_h, dst_h);
        assert!(dst_h < 1294);
        // Rejects non-shrinking or overly short targets.
        assert_eq!(compute_vertical_slice(1000, 1000, 100, false), None);
        assert_eq!(compute_vertical_slice(1000, 120, 100, false), None);

        // DXT-rounded dimensions match their unrounded DDS header spec.
        let dxt_spec = AdaptiveBgSpec { orig_w: 543, orig_h: 918, target_h: 670, bottom_keep: 100 };
        assert!(dims_match_adaptive_spec(543, 918, dxt_spec));
        assert!(dims_match_adaptive_spec(544, 920, dxt_spec));
        assert!(!dims_match_adaptive_spec(540, 918, dxt_spec));
    }
}

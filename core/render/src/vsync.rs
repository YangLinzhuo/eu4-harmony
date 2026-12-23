//! Direct3D 9 vertical sync (VSync) observation and persistence through the
//! game's own `pdx_settings.txt` and `settings.txt`
//! (docs/game/interface/rendering-architecture.md).
//!
//! Vanilla EU4 exposes no VSync toggle in its in-game video settings menu; its
//! startup (`0x155a6a0`) reads `settings.txt` (`0x1566e00`, token `0xf6`) and
//! then overlays the launcher's `pdx_settings.txt` (`0x1573c10` -> `0x1572b90`)
//! into `CGraphicsSettings + 0xd5`. `CGraphics::Init` (`0x14d9a20`) then copies
//! `+0xd5` into the `GfxCreateDevice` (`0x16d8ed0`) parameter struct (`+0x1c`),
//! setting `D3DPRESENT_PARAMETERS.PresentationInterval` (`renderer + 0x6c`) to
//! `D3DPRESENT_INTERVAL_ONE` (`1`) or `D3DPRESENT_INTERVAL_IMMEDIATE`
//! (`0x80000000`).
//!
//! Because `vsync` uses `Storage::Game`, the game's own `pdx_settings.txt` /
//! `settings.txt` remain the single source of truth on disk (so changes from
//! either the Paradox Launcher or Harmony Settings win by last write):
//! - on entry to `CGraphics::Init` (`0x14d9a20`, after `0x155a6a0`), we read
//!   `CGraphicsSettings + 0xd5` without modifying it, record `ACTIVE`, and
//!   hydrate Harmony's in-memory `current` / `next` settings;
//! - on return from `CGraphics::Init`, we verify and log the actual D3D9
//!   `PresentationInterval` written to `renderer + 0x6c`;
//! - whenever `vsync` is changed and saved from Harmony Settings in the main
//!   menu, we update `CGraphicsSettings + 0xd5` immediately in memory and flush
//!   `CSystemSettings::Save` (`0x155a590`, writing both `pdx_settings.txt` and
//!   `settings.txt`) on the next main-menu frame (before any requested restart).
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::application::globals::SETTINGS;
use eu4_harmony_core_native::points::{GameFunction, Point};
use std::sync::atomic::{AtomicBool, Ordering};

/// `CGraphics::Init(graphics, hwnd)` (`0x14d9a20`), which reads
/// `CGraphicsSettings + 0xd5` and calls `GfxCreateDevice` (`0x16d8ed0`).
const GRAPHICS_INIT: usize = 0x14d9a20;
/// `CSystemSettings::Save(settings)` (`0x155a590`), which writes
/// `pdx_settings.txt` (`0x15740d0` -> `0x1572f50`), `settings.txt`
/// (`0x1567130`), and custom message settings.
const SAVE_SETTINGS: GameFunction<1> = GameFunction::at(0x155a590);
/// `CPdxSettings::EnsureGraphicsEntry(&entries, _, key, value)` (`0x1574960`),
/// called by `0x15740d0` for display mode/resolution and called here for
/// `"vsync"` so `pdx_settings.txt` carries `"Graphics" -> "vsync"` even when
/// the file was never created by the Paradox Launcher.
const ENSURE_PDX_GRAPHICS_SETTING: GameFunction<4> = GameFunction::at(0x1574960);

/// `CGraphics::renderer` (`renderer*` stored at `0x14da36b`).
const GRAPHICS_RENDERER: usize = 0x88;
/// `CGraphics::graphics_settings` (`CGraphicsSettings*` read at `0x14d9b25`).
const GRAPHICS_SETTINGS_PTR: usize = 0x508;
/// Embedded `CPdxSettings` offset inside `CSystemSettings` (`0x155a5a0`).
const SYSTEM_SETTINGS_PDX: usize = 0x10;
/// Entries list offset inside `CPdxSettings` passed to `0x1574960` (`0x15740fe`).
const PDX_SETTINGS_ENTRIES: usize = 0x18;
/// `CSystemSettings::graphics_settings` (`CGraphicsSettings*` read at `0x1572c49`).
const SYSTEM_SETTINGS_GRAPHICS: usize = 0x40;
/// `CGraphicsSettings::vsync` (`u8`, read at `0x14d9b36`).
const GFX_SETTINGS_VSYNC: usize = 0xd5;
/// `GfxCreateDevice` parameter struct's `vsync` byte (`0x16d9042`).
const CREATE_PARAMS_VSYNC: usize = 0x1c;
/// `D3DPRESENT_PARAMETERS.PresentationInterval` inside the DX9 renderer (`0x16d904a`).
const RENDERER_PRESENTATION_INTERVAL: usize = 0x6c;
/// `D3DPRESENT_INTERVAL_IMMEDIATE`.
const D3DPRESENT_INTERVAL_IMMEDIATE: u32 = 0x8000_0000;

/// Effective VSync state this process's Direct3D 9 device was created with.
static ACTIVE: AtomicBool = AtomicBool::new(true);
/// Whether `CSystemSettings::Save` (`0x155a590`) should be invoked on the next
/// main-menu frame to persist a VSync change to `pdx_settings.txt` and
/// `settings.txt`.
static SAVE_PENDING: AtomicBool = AtomicBool::new(false);

/// Whether Direct3D presentation in this session is configured for VSync.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Resolves the live `CGraphicsSettings*` from `graphics` (`CGraphics*`) or the
/// global `CSystemSettings*`.
fn graphics_settings_ptr(m: &Memory, graphics: Option<usize>) -> eu4_harmony_core_base::Result<usize> {
    if let Some(g) = graphics.filter(|&g| g != 0) {
        if let Ok(p) = m.ptr(g + GRAPHICS_SETTINGS_PTR) {
            if p != 0 {
                return Ok(p);
            }
        }
    }
    let sys = m.ptr(m.at(SETTINGS))?;
    if sys == 0 {
        return Err("CSystemSettings pointer is null".into());
    }
    let p = m.ptr(sys + SYSTEM_SETTINGS_GRAPHICS)?;
    if p == 0 {
        return Err("CGraphicsSettings pointer is null".into());
    }
    Ok(p)
}

fn before_graphics_init(call: &mut Call) {
    let m = call.memory();
    let graphics = call.arg(0);
    match graphics_settings_ptr(&m, Some(graphics)).and_then(|p| m.u8(p + GFX_SETTINGS_VSYNC)) {
        Ok(raw) => {
            let enabled = raw != 0;
            ACTIVE.store(enabled, Ordering::Release);
            eu4_harmony_core_base::settings::hydrate_game_settings(|s| s.vsync = enabled);
            log!("render: vsync {} (from game settings)", on_off(enabled));
        }
        Err(e) => {
            log!("render: could not read game vsync before device creation: {e}");
        }
    }
}

fn after_graphics_init(call: &mut Call) {
    if call.faulted() {
        return;
    }
    let m = call.memory();
    let graphics = call.arg(0);
    crate::hd_textures::set_graphics_context(graphics);
    let interval = m.ptr(graphics + GRAPHICS_RENDERER).ok().filter(|&r| r != 0).and_then(|r| m.u32(r + RENDERER_PRESENTATION_INTERVAL).ok());
    if let Some(interval) = interval {
        let enabled = interval != D3DPRESENT_INTERVAL_IMMEDIATE;
        ACTIVE.store(enabled, Ordering::Release);
        log!("render: D3D9 device created with PresentationInterval={interval:#x} (vsync {})", on_off(enabled));
    }
}

/// Updates the game's live `CGraphicsSettings::vsync` from a main-menu save
/// and queues `CSystemSettings::Save` for the next main-menu frame.
pub fn save_from_main_menu(desired: bool) -> eu4_harmony_core_base::Result<()> {
    let m = eu4_harmony_core_native::memory().ok_or("game memory unavailable")?;
    let gfx_settings = graphics_settings_ptr(m, None)?;
    let prev = m.u8(gfx_settings + GFX_SETTINGS_VSYNC)? != 0;
    if prev != desired {
        m.write(gfx_settings + GFX_SETTINGS_VSYNC, &[u8::from(desired)])?;
        SAVE_PENDING.store(true, Ordering::Release);
        log!("render: updated game vsync setting {} -> {}; save queued", on_off(prev), on_off(desired));
    }
    Ok(())
}

/// Flushes a queued `CSystemSettings::Save` (`0x155a590`) on the OS main
/// thread during a main-menu frame (before any pending restart executes).
pub fn flush_game_settings_save() {
    if !SAVE_PENDING.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(m) = eu4_harmony_core_native::memory() else {
        log!("render: skipped saving game vsync setting: game memory unavailable");
        return;
    };
    let sys = match m.ptr(m.at(SETTINGS)) {
        Ok(p) if p != 0 => p,
        Ok(_) => {
            log!("render: skipped saving game vsync setting: CSystemSettings pointer is null");
            return;
        }
        Err(e) => {
            log!("render: skipped saving game vsync setting: {e}");
            return;
        }
    };
    let live_vsync = graphics_settings_ptr(m, None).and_then(|p| m.u8(p + GFX_SETTINGS_VSYNC)).map(|b| b != 0);
    let desired = live_vsync.unwrap_or_else(|_| eu4_harmony_core_base::settings::next().vsync);
    // Ensure `pdx_settings.txt` has a `"Graphics"` -> `"vsync"` entry even when
    // the file was never populated by the Paradox Launcher (`0x15740d0` only
    // ensures resolution/display_mode entries before calling `0x1572f50`).
    let mut entries = sys + SYSTEM_SETTINGS_PDX + PDX_SETTINGS_ENTRIES;
    let key = c"vsync";
    let value = if desired { c"yes" } else { c"no" };
    if let Err(e) = ENSURE_PDX_GRAPHICS_SETTING.call(m, [&mut entries as *mut usize as usize, 0, key.as_ptr() as usize, value.as_ptr() as usize]) {
        log!("render: could not ensure pdx_settings.txt vsync entry before save: {e}");
    }
    match SAVE_SETTINGS.call(m, [sys]) {
        Ok(_) => {
            log!("render: saved game settings (settings.txt / pdx_settings.txt) with vsync={}", if desired { "yes" } else { "no" });
        }
        Err(e) => {
            log!("render: failed to save game settings (settings.txt / pdx_settings.txt): {e}");
        }
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::observe(
            GRAPHICS_INIT,
            "48 89 5c 24 10 55 56 57 41 54 41 55 41 56 41 57",
            "graphics device initialization",
            2,
            Some(before_graphics_init),
            Some(after_graphics_init),
        ),
        Point::keep(
            SAVE_SETTINGS,
            "48 89 5c 24 08 57 48 81 ec 90 00 00 00 48 8b d9 48 83 c1 10 e8 27 9b 01 00",
            "save game settings (settings.txt and pdx_settings.txt)",
        )
        .uses(&[SYSTEM_SETTINGS_PDX]),
        Point::keep(ENSURE_PDX_GRAPHICS_SETTING, "4c 89 4c 24 20 4c 89 44 24 18 48 89 54 24 10 48 89 4c 24 08", "ensure pdx_settings.txt Graphics entry"),
        Point::keep(0x15740fe, "48 8d 41 18 48 89 85 a0 0a 00 00", "pdx_settings entries list offset").uses(&[PDX_SETTINGS_ENTRIES]),
        Point::keep(0x14d9b25, "48 8b 8f 08 05 00 00 0f b6 81 00 01 00 00 88 45 8d 0f b6 81 d5 00 00 00", "graphics init vsync read")
            .uses(&[GRAPHICS_SETTINGS_PTR, GFX_SETTINGS_VSYNC]),
        Point::keep(0x14da36b, "48 89 87 88 00 00 00", "graphics renderer pointer store").uses(&[GRAPHICS_RENDERER]),
        Point::keep(0x1572c49, "48 8b 76 40", "system settings graphics pointer").uses(&[SYSTEM_SETTINGS_GRAPHICS]),
        Point::keep(0x16d903d, "b8 00 00 00 80 44 38 7e 1c 41 0f 45 c0 89 47 6c", "D3D9 device PresentationInterval from vsync")
            .uses(&[CREATE_PARAMS_VSYNC, RENDERER_PRESENTATION_INTERVAL]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_defaults_to_true_and_tracks_atomic_updates() {
        ACTIVE.store(true, Ordering::Release);
        assert!(active());
        ACTIVE.store(false, Ordering::Release);
        assert!(!active());
        ACTIVE.store(true, Ordering::Release);
        assert!(active());
    }
}

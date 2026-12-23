//! Optional coexistence bridge for `EU4-Perf-Accelerator` (`plugins\eu4_perf_accel.dll`).
//!
//! When `plugins\eu4_perf_accel.dll` is present in the game folder, Harmony:
//! 1. Yields conflicting speed-ups (`trigger-switch`, whose compact case arena
//!    empties the native `CTriggerSwitchEffect` token vector read by Perf's O(1)
//!    dispatcher) before installing Harmony's own dependency points;
//! 2. Verifies and installs all Harmony dependency points first so byte-level
//!    baseline checks succeed against pristine `eu4.exe`;
//! 3. Sets `EU4_HARMONY_COEXIST=1` so Perf skips `DllMain` auto-init, loads the
//!    DLL, resolves its coexistence C ABI exports, and initializes Perf's
//!    non-conflicting M&T 3.0 script/JIT acceleration layer;
//! 4. Bridges `CWorld::DailyUpdate` (`0x758430`), world-reset transitions, and
//!    shutdown cleanly under Harmony's dual-thread synchronization model.
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type InitForHarmonyFn = unsafe extern "C" fn(usize, *const u8) -> i32;
type DailyHookFn = unsafe extern "C" fn(u64);
type WorldResetFn = unsafe extern "C" fn();
type ShutdownFn = unsafe extern "C" fn(i32);

struct PerfBridge {
    on_daily_begin: DailyHookFn,
    on_daily_end: DailyHookFn,
    on_world_reset: WorldResetFn,
    shutdown: ShutdownFn,
}

static BRIDGE: OnceLock<PerfBridge> = OnceLock::new();
static STATUS: OnceLock<String> = OnceLock::new();
static SHUT_DOWN: AtomicBool = AtomicBool::new(false);

/// Speed-ups that Harmony yields when `eu4_perf_accel.dll` is present so Perf's
/// M&T 3.0 heavy-script layer operates on native data structures.
const COEXIST_GAME_PATHS: &[&str] = &["trigger-switch"];

/// Locates `<game_dir>\plugins\eu4_perf_accel.dll` if installed.
pub(crate) fn plugin_path(game_dir: &Path) -> Option<PathBuf> {
    let path = game_dir.join("plugins").join("eu4_perf_accel.dll");
    path.is_file().then_some(path)
}

/// Returns the Harmony speed-up names that must be left on the game's native
/// path when `eu4_perf_accel.dll` is present.
pub(crate) fn coexist_game_paths(game_dir: &Path) -> &'static [&'static str] {
    if plugin_path(game_dir).is_some() {
        COEXIST_GAME_PATHS
    } else {
        &[]
    }
}

/// Merges `dev.toml` game-paths with coexistence exclusions without duplicates.
pub(crate) fn merge_game_paths(dev_game_paths: &[String], extra: &[&str]) -> Vec<String> {
    let mut merged = dev_game_paths.to_vec();
    for &name in extra {
        if !merged.iter().any(|existing| existing == name) {
            merged.push(name.to_string());
        }
    }
    merged
}

/// One-line coexistence status for Harmony's startup report, when Perf was
/// detected in `<game_dir>\plugins\`.
pub(crate) fn status_line() -> Option<&'static str> {
    STATUS.get().map(String::as_str)
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// Loads `plugins\eu4_perf_accel.dll` in coexistence mode after Harmony has
/// finished verifying and installing all of its own dependency points.
pub(crate) fn init_after_harmony_install(game_dir: &Path, eu4_base: usize) {
    let Some(dll_path) = plugin_path(game_dir) else {
        return;
    };

    let env_key = wide(OsStr::new("EU4_HARMONY_COEXIST"));
    let env_val = wide(OsStr::new("1"));
    unsafe {
        SetEnvironmentVariableW(env_key.as_ptr(), env_val.as_ptr());
    }

    let dll_wide = wide(dll_path.as_os_str());
    let module = unsafe { LoadLibraryW(dll_wide.as_ptr()) };
    if module.is_null() {
        let err = unsafe { GetLastError() };
        let msg = format!("perf bridge: failed to load {} (Windows error {err})", dll_path.display());
        log!("{msg}");
        let _ = STATUS.set(msg);
        return;
    }

    let resolved = unsafe {
        let init = GetProcAddress(module, c"eu4_perf_init_for_harmony".as_ptr().cast::<u8>());
        let on_daily_begin = GetProcAddress(module, c"eu4_perf_on_daily_begin".as_ptr().cast::<u8>());
        let on_daily_end = GetProcAddress(module, c"eu4_perf_on_daily_end".as_ptr().cast::<u8>());
        let on_world_reset = GetProcAddress(module, c"eu4_perf_on_world_reset".as_ptr().cast::<u8>());
        let shutdown = GetProcAddress(module, c"eu4_perf_shutdown".as_ptr().cast::<u8>());
        match (init, on_daily_begin, on_daily_end, on_world_reset, shutdown) {
            (Some(init), Some(begin), Some(end), Some(reset), Some(shut)) => Some((
                std::mem::transmute::<unsafe extern "system" fn() -> isize, InitForHarmonyFn>(init),
                PerfBridge {
                    on_daily_begin: std::mem::transmute::<unsafe extern "system" fn() -> isize, DailyHookFn>(begin),
                    on_daily_end: std::mem::transmute::<unsafe extern "system" fn() -> isize, DailyHookFn>(end),
                    on_world_reset: std::mem::transmute::<unsafe extern "system" fn() -> isize, WorldResetFn>(reset),
                    shutdown: std::mem::transmute::<unsafe extern "system" fn() -> isize, ShutdownFn>(shut),
                },
            )),
            _ => None,
        }
    };

    let Some((init_fn, bridge)) = resolved else {
        let msg = format!("perf bridge: {} lacks Harmony coexistence exports (update eu4_perf_accel.dll); skipped", dll_path.display());
        log!("{msg}");
        let _ = STATUS.set(msg);
        return;
    };

    let ok = unsafe { init_fn(eu4_base, std::ptr::null()) };
    if ok == 0 {
        let msg = format!("perf bridge: {} reported inactive/disabled during coexistence init", dll_path.display());
        log!("{msg}");
        let _ = STATUS.set(msg);
        return;
    }

    let _ = BRIDGE.set(bridge);
    let msg = format!("perf bridge: active ({}; yielded: {})", dll_path.display(), COEXIST_GAME_PATHS.join(", "));
    log!("{msg}");
    let _ = STATUS.set(msg);
}

pub(crate) fn on_daily_begin(world_ptr: u64) {
    if let Some(b) = BRIDGE.get() {
        unsafe { (b.on_daily_begin)(world_ptr) };
    }
}

pub(crate) fn on_daily_end(world_ptr: u64) {
    if let Some(b) = BRIDGE.get() {
        unsafe { (b.on_daily_end)(world_ptr) };
    }
}

pub(crate) fn on_world_reset() {
    if let Some(b) = BRIDGE.get() {
        unsafe { (b.on_world_reset)() };
    }
}

pub(crate) fn shutdown(process_terminating: bool) {
    if SHUT_DOWN.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(b) = BRIDGE.get() {
        unsafe { (b.shutdown)(i32::from(process_terminating)) };
    }
}

#[cfg(test)]
mod tests {
    use super::{coexist_game_paths, merge_game_paths, plugin_path};

    #[test]
    fn merge_game_paths_deduplicates_and_preserves_order() {
        let dev = vec!["music".to_string(), "trigger-switch".to_string()];
        let merged = merge_game_paths(&dev, &["trigger-switch", "saving"]);
        assert_eq!(merged, vec!["music", "trigger-switch", "saving"]);
    }

    #[test]
    fn plugin_path_and_coexist_paths_follow_dll_presence() {
        let dir = std::env::temp_dir().join(format!("eu4harmony-perf-bridge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plugins")).unwrap();

        assert!(plugin_path(&dir).is_none());
        assert!(coexist_game_paths(&dir).is_empty());

        let dll = dir.join("plugins").join("eu4_perf_accel.dll");
        std::fs::write(&dll, b"stub").unwrap();
        assert_eq!(plugin_path(&dir).as_deref(), Some(dll.as_path()));
        assert_eq!(coexist_game_paths(&dir), ["trigger-switch"].as_slice());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

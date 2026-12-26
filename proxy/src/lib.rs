//! `version.dll` proxy (ADR version-proxy-injection). The Windows loader maps
//! this DLL into the game process because `eu4.exe` imports VERSION.dll and the
//! game directory is searched before System32. Every export is forwarded to the
//! System32 version.dll; on process attach the Harmony core is loaded and
//! bootstrapped. A `version.dll` that was in the game root before is kept as a
//! backup in `eu4-harmony/` and never loaded, so only the framework changes the
//! game's text code.
//!
//! The core is the one `-harmony_core=<path>` on the game's command line
//! names, as a test game runs a core of its own (docs/dev-tools.md#test-games); a
//! core named there that does not load ends the game, which would otherwise
//! run without the core it was started for. Else it is the first there is of
//! `eu4-harmony\eu4_harmony_core.dll` beside this DLL, where a developer or
//! manual archive installs it, and the same file in Harmony's own Workshop
//! items across Steam libraries, where players get it and Steam updates it
//! (ADR the-framework-ships-on-the-workshop). If no core is found, the proxy
//! logs the searched paths into `proxy.log` in the user folder's
//! `eu4-harmony\logs\` and lets the game run unmodified without a message box,
//! so unsubscribing on the Workshop returns the game to vanilla without
//! deleting `version.dll` (ADR proxy-silent-when-core-missing). If a core is
//! found but fails to load or lacks `eu4_harmony_bootstrap`, the proxy logs the
//! failure, shows a warning message box (unless running unattended), and lets
//! the game run unmodified.
//!
//! DllMain runs under the Windows loader lock, so it avoids loading the core
//! or enabling hooks there. Instead it patches the single `KERNEL32.dll`
//! `GetStartupInfoW` IAT slot in `eu4.exe`, which MSVC's CRT calls during
//! startup (`__acrt_initialize_lowio` / `__scrt_get_show_window_mode`)
//! immediately after the loader releases the loader lock and before C++ static
//! initializers and `WinMain`/`main` begin. That hook restores the IAT slot,
//! invokes the real `GetStartupInfoW`, and then loads and bootstraps the core
//! on the main thread with no loader lock held.
use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, Once, OnceLock,
    },
};
use windows_sys::Win32::{
    Foundation::{GetLastError, HMODULE},
    System::{
        Environment::GetCommandLineW,
        LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH},
        Memory::{VirtualProtect, PAGE_READWRITE},
        SystemInformation::GetSystemDirectoryW,
        Threading::{GetCurrentProcess, TerminateProcess},
    },
};

mod exports;
mod notice;

include!(concat!(env!("OUT_DIR"), "/export_table.rs"));

/// Resolved addresses of the real version.dll exports, indexed like
/// `EXPORT_NAMES`. Zero means "not resolved yet"; `usize::MAX` means
/// "lookup failed".
static TABLE: [AtomicUsize; EXPORT_COUNT] = [const { AtomicUsize::new(0) }; EXPORT_COUNT];
/// HMODULE of the DLL we forward to.
static FORWARD: AtomicUsize = AtomicUsize::new(0);
static GAME_DIR: OnceLock<PathBuf> = OnceLock::new();

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn system_version() -> Vec<u16> {
    let mut buf = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let mut path = buf[..n.min(buf.len())].to_vec();
    path.extend("\\version.dll".encode_utf16());
    path.push(0);
    path
}

fn forward_module() -> HMODULE {
    let current = FORWARD.load(Ordering::Acquire);
    if current != 0 {
        return current as HMODULE;
    }
    let path = system_version();
    let module = unsafe { LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        report(&format!("LoadLibrary of forward target failed: {}", unsafe { GetLastError() }));
        return std::ptr::null_mut();
    }
    match FORWARD.compare_exchange(0, module as usize, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => module,
        Err(existing) => existing as HMODULE,
    }
}

/// Resolves and caches the real `System32\version.dll` function address for
/// export `index`. Returns `0` if the export cannot be resolved.
pub(crate) fn resolve(index: usize) -> usize {
    let cached = TABLE[index].load(Ordering::Acquire);
    if cached != 0 {
        return if cached == usize::MAX { 0 } else { cached };
    }
    let module = forward_module();
    let name = EXPORT_NAMES[index];
    let address = if module.is_null() {
        0
    } else if let Some(ordinal) = name.strip_prefix('#') {
        let ordinal: usize = ordinal.parse().unwrap_or(0);
        unsafe { GetProcAddress(module, ordinal as *const u8) }.map_or(0, |f| f as usize)
    } else {
        let name = format!("{name}\0");
        unsafe { GetProcAddress(module, name.as_ptr()) }.map_or(0, |f| f as usize)
    };
    if address == 0 {
        report(&format!("export {name} not found in forward target"));
        TABLE[index].store(usize::MAX, Ordering::Release);
    } else {
        TABLE[index].store(address, Ordering::Release);
    }
    address
}

/// What the proxy offers the core besides loading it, which a core reads
/// through [`eu4_harmony_proxy_interface`]. Raised when that changes, so
/// that a core needing more than an older proxy offers can tell the player
/// to copy `version.dll` again: Steam updates the core, never this file.
/// 1: the proxy that finds the core in Harmony's Workshop item. A proxy
/// without the export is 0.
const INTERFACE: u32 = 1;

/// The interface this proxy offers the core. A core reads it from the
/// module, so it can tell an old proxy (no export, 0) from a new one.
#[no_mangle]
pub extern "system" fn eu4_harmony_proxy_interface() -> u32 {
    INTERFACE
}

/// Writes a line to `proxy.log`, in the user folder's `eu4-harmony\logs\`
/// beside the core's log, or in the game folder's when the user folder
/// cannot be found.
fn report(message: &str) {
    static LOGS: OnceLock<Option<PathBuf>> = OnceLock::new();
    let logs = LOGS.get_or_init(|| {
        let game = GAME_DIR.get()?;
        let base = eu4_harmony_folders::user_dir_of(&command_line(), Some(game)).unwrap_or_else(|_| game.clone());
        Some(base.join("eu4-harmony").join("logs"))
    });
    static JOURNAL: Mutex<Option<eu4_harmony_logging::Journal>> = Mutex::new(None);
    if let Some(logs) = logs {
        // Never wait on another thread while under the Windows loader lock.
        if let Ok(mut journal) = JOURNAL.try_lock() {
            if journal.is_none() {
                *journal = eu4_harmony_logging::Journal::open(logs, eu4_harmony_logging::PROXY).ok();
            }
            if let Some(journal) = journal.as_mut() {
                let _ = journal.write(eu4_harmony_logging::Kind::Critical, message);
            }
        }
    }
}

/// Original `eu4.exe` IAT slot address and target for `KERNEL32!GetStartupInfoW`,
/// used to defer core loading and MinHook installation until after `DllMain`
/// exits and Windows releases the loader lock.
static IAT_SLOT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_STARTUP_INFO_W: AtomicUsize = AtomicUsize::new(0);
static BOOTSTRAP_ONCE: Once = Once::new();

/// Reads a NUL-terminated ASCII C string starting at `base + rva` within an
/// image of `image_size` bytes.
unsafe fn image_cstr(base: usize, image_size: usize, rva: usize) -> Option<&'static [u8]> {
    if rva == 0 || rva >= image_size {
        return None;
    }
    let max_len = (image_size - rva).min(512);
    let bytes = std::slice::from_raw_parts((base + rva) as *const u8, max_len);
    let len = bytes.iter().position(|&b| b == 0)?;
    Some(&bytes[..len])
}

/// Locates the in-memory PE64 Import Address Table slot for `dll_name`!
/// `fn_name` inside the mapped PE image at `module`.
unsafe fn find_iat_slot(module: HMODULE, dll_name: &str, fn_name: &str) -> Option<*mut usize> {
    let base = module as usize;
    if base == 0 {
        return None;
    }
    // DOS header: `e_magic == "MZ"` and `e_lfanew` at +0x3c.
    if *(base as *const u16) != 0x5A4D {
        return None;
    }
    let lfanew = *((base + 0x3c) as *const u32) as usize;
    if !(0x40..=0x10_0000).contains(&lfanew) {
        return None;
    }
    let nt = base + lfanew;
    // PE signature "PE\0\0" and PE32+ OptionalHeader magic 0x20b.
    if *(nt as *const u32) != 0x0000_4550 {
        return None;
    }
    let opt = nt + 24;
    if *(opt as *const u16) != 0x020b {
        return None;
    }
    let image_size = *((opt + 0x38) as *const u32) as usize;
    let num_dirs = *((opt + 0x6c) as *const u32) as usize;
    if image_size < 0x1000 || num_dirs <= 1 {
        return None;
    }
    // DataDirectory[1] is IMAGE_DIRECTORY_ENTRY_IMPORT (at OptionalHeader + 0x70 + 8).
    let import_rva = *((opt + 0x78) as *const u32) as usize;
    let import_size = *((opt + 0x7c) as *const u32) as usize;
    if import_rva == 0 || import_size < 20 || import_rva.saturating_add(import_size) > image_size {
        return None;
    }
    let mut desc = import_rva;
    while desc + 20 <= image_size {
        let orig_first_thunk = *((base + desc) as *const u32) as usize;
        let name_rva = *((base + desc + 12) as *const u32) as usize;
        let first_thunk = *((base + desc + 16) as *const u32) as usize;
        if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
            break;
        }
        if name_rva != 0 && orig_first_thunk != 0 && first_thunk != 0 {
            if let Some(name) = image_cstr(base, image_size, name_rva) {
                if name.eq_ignore_ascii_case(dll_name.as_bytes()) {
                    let mut idx = 0usize;
                    while orig_first_thunk + idx * 8 + 8 <= image_size && first_thunk + idx * 8 + 8 <= image_size {
                        let thunk = *((base + orig_first_thunk + idx * 8) as *const u64);
                        if thunk == 0 {
                            break;
                        }
                        // Skip ordinal imports (high bit set).
                        if (thunk & (1u64 << 63)) == 0 {
                            let hint_name_rva = thunk as usize;
                            if let Some(sym) = image_cstr(base, image_size, hint_name_rva.saturating_add(2)) {
                                if sym == fn_name.as_bytes() {
                                    return Some((base + first_thunk + idx * 8) as *mut usize);
                                }
                            }
                        }
                        idx += 1;
                    }
                }
            }
        }
        desc += 20;
    }
    None
}

unsafe fn write_iat_slot(slot: *mut usize, value: usize) -> bool {
    let mut old_protect = 0u32;
    if VirtualProtect(slot as *const c_void, std::mem::size_of::<usize>(), PAGE_READWRITE, &mut old_protect) == 0 {
        return false;
    }
    (*(slot as *const AtomicUsize)).store(value, Ordering::Release);
    let _ = VirtualProtect(slot as *const c_void, std::mem::size_of::<usize>(), old_protect, &mut old_protect);
    true
}

fn install_deferred_bootstrap() -> Result<(), String> {
    unsafe {
        let exe = GetModuleHandleW(std::ptr::null());
        if exe.is_null() {
            return Err(format!("GetModuleHandleW(null) failed: error {}", GetLastError()));
        }
        let Some(slot) = find_iat_slot(exe, "KERNEL32.dll", "GetStartupInfoW") else {
            return Err("KERNEL32.dll!GetStartupInfoW not found in host IAT".into());
        };
        let orig = (*(slot as *const AtomicUsize)).load(Ordering::Acquire);
        if orig == 0 {
            return Err("KERNEL32.dll!GetStartupInfoW IAT slot is null".into());
        }
        IAT_SLOT.store(slot as usize, Ordering::Release);
        ORIG_GET_STARTUP_INFO_W.store(orig, Ordering::Release);
        if !write_iat_slot(slot, deferred_get_startup_info_w as *const () as usize) {
            let err = GetLastError();
            IAT_SLOT.store(0, Ordering::Release);
            ORIG_GET_STARTUP_INFO_W.store(0, Ordering::Release);
            return Err(format!("VirtualProtect on IAT slot failed: error {err}"));
        }
        Ok(())
    }
}

fn report_panic(where_: &str, payload: Box<dyn std::any::Any + Send>) {
    let detail = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    };
    report(&format!("proxy panicked in {where_}: {detail}"));
}

unsafe extern "system" fn deferred_get_startup_info_w(startup_info: *mut c_void) {
    let orig = ORIG_GET_STARTUP_INFO_W.load(Ordering::Acquire);
    let slot = IAT_SLOT.swap(0, Ordering::AcqRel);
    if slot != 0 && orig != 0 && !write_iat_slot(slot as *mut usize, orig) {
        report(&format!("failed to restore GetStartupInfoW IAT slot: error {}", GetLastError()));
    }
    if orig != 0 {
        let real: unsafe extern "system" fn(*mut c_void) = std::mem::transmute(orig);
        real(startup_info);
    }
    if let Err(payload) = std::panic::catch_unwind(|| load_core_once(false)) {
        report_panic("deferred bootstrap", payload);
    }
}

fn load_core_once(under_loader_lock: bool) {
    BOOTSTRAP_ONCE.call_once(|| load_core(under_loader_lock));
}

fn load_core(under_loader_lock: bool) {
    let Some(dir) = GAME_DIR.get() else { return };
    let cmd = command_line();
    let named = switch(&cmd, "harmony_core").map(PathBuf::from);
    let core_path = match &named {
        Some(path) => path.clone(),
        None => {
            let local = dir.join(eu4_harmony_folders::HARMONY).join("eu4_harmony_core.dll");
            if local.is_file() {
                local
            } else {
                let places = eu4_harmony_folders::default_core_places(dir);
                match places.iter().find(|p| p.is_file()) {
                    Some(found) => found.clone(),
                    None => {
                        let looked: Vec<String> = places.iter().map(|p| p.display().to_string()).collect();
                        report(&format!("no core found, so the game runs without Harmony; looked at {}", looked.join(", ")));
                        return;
                    }
                }
            }
        }
    };
    let core = unsafe { LoadLibraryExW(wide(&core_path).as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if core.is_null() {
        let error = unsafe { GetLastError() };
        report(&format!("failed to load {}: error {error}", core_path.display()));
        if named.is_some() {
            report("ending the game: the core -harmony_core names did not load");
            // Use TerminateProcess rather than ExitProcess/std::process::exit:
            // this path can run under the Windows loader lock (fallback) or
            // mid-CRT initialization where LdrShutdownProcess risks deadlocking.
            unsafe { TerminateProcess(GetCurrentProcess(), 3) };
            return;
        }
        notice::tell(dir, &cmd, notice::CoreProblem::LoadFailed { path: &core_path, error }, under_loader_lock);
        return;
    }
    let Some(bootstrap) = (unsafe { GetProcAddress(core, c"eu4_harmony_bootstrap".as_ptr() as *const u8) }) else {
        report(&format!("{} has no eu4_harmony_bootstrap export", core_path.display()));
        if named.is_none() {
            notice::tell(dir, &cmd, notice::CoreProblem::MissingBootstrap { path: &core_path }, under_loader_lock);
        }
        return;
    };
    let bootstrap: extern "system" fn() -> u32 = unsafe { std::mem::transmute(bootstrap) };
    let code = bootstrap();
    if code != 0 {
        report(&format!("eu4_harmony_bootstrap of {} returned {code}", core_path.display()));
    }
}

fn attach(instance: HMODULE) {
    unsafe { DisableThreadLibraryCalls(instance) };
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetModuleFileNameW(instance, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let own = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    let Some(dir) = own.parent().map(Path::to_path_buf) else { return };
    let _ = GAME_DIR.set(dir);

    // Other programs in the game folder (the launcher's helpers) can pull this
    // DLL in too; they only get forwarding.
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 {
        report(&format!("failed to query host executable path: error {}", unsafe { GetLastError() }));
        return;
    }
    let host = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    if !host.file_name().is_some_and(|f| f.eq_ignore_ascii_case("eu4.exe")) {
        return;
    }

    // Defer core loading and MinHook installation until after DllMain exits and
    // Windows releases the loader lock. Fall back to immediate loading only if
    // the host PE does not import KERNEL32!GetStartupInfoW via its IAT.
    if let Err(why) = install_deferred_bootstrap() {
        report(&format!("deferred bootstrap unavailable ({why}); falling back to loading core under loader lock"));
        load_core_once(true);
    }
}

/// The game's command line.
fn command_line() -> String {
    unsafe {
        let line = GetCommandLineW();
        let len = (0..).take_while(|&i| *line.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(line, len))
    }
}

fn switch(line: &str, name: &str) -> Option<String> {
    eu4_harmony_folders::switch_value(line, &format!("-{name}")).filter(|v| !v.is_empty())
}

extern "C" {
    fn eu4h_register_attach(callback: extern "C" fn(HMODULE));
}

extern "C" fn dll_attach(instance: HMODULE) {
    // Never let a panic unwind into the loader.
    if let Err(payload) = std::panic::catch_unwind(|| attach(instance)) {
        report_panic("DllMain", payload);
    }
}

// Register `dll_attach` during MSVC CRT static initialization (.CRT$XCU),
// which runs right before `_DllMainCRTStartup` calls `src/dllmain.c`'s DllMain.
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static REGISTER_ATTACH: extern "C" fn() = {
    extern "C" fn init() {
        unsafe { eu4h_register_attach(dll_attach) };
    }
    init
};

#[cfg(test)]
mod tests {
    /// The core is named as the framework reads its other switches.
    #[test]
    fn the_core_named_is_read_as_the_folders_crate_reads_a_switch() {
        assert_eq!(super::switch(r"eu4.exe -harmony_core=D:\two.dll", "harmony_core").as_deref(), Some(r"D:\two.dll"));
        assert_eq!(super::switch("eu4.exe -harmony_core= -debug", "harmony_core"), None);
    }

    /// The interface a core reads from the proxy.
    #[test]
    fn the_proxy_offers_its_interface() {
        assert_eq!(super::eu4_harmony_proxy_interface(), super::INTERFACE);
        const { assert!(super::INTERFACE >= 1, "a proxy without the export is 0") };
    }

    /// The PE64 IAT walker locates live `KERNEL32.dll` imports in the running
    /// executable and rejects missing imports or null handles.
    #[test]
    fn iat_walker_resolves_live_kernel32_slot_and_rejects_missing_symbols() {
        unsafe {
            assert!(super::find_iat_slot(std::ptr::null_mut(), "KERNEL32.dll", "GetCurrentProcessId").is_none());
            let exe = super::GetModuleHandleW(std::ptr::null());
            assert!(super::find_iat_slot(exe, "KERNEL32.dll", "NoSuchSymbol_EU4Harmony").is_none());
            assert!(super::find_iat_slot(exe, "NONEXISTENT_EU4H.dll", "GetCurrentProcessId").is_none());

            let k32_name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
            let k32 = super::GetModuleHandleW(k32_name.as_ptr());
            assert!(!k32.is_null());
            let slot = super::find_iat_slot(exe, "KERNEL32.dll", "GetCurrentProcessId").expect("Rust test exe imports KERNEL32!GetCurrentProcessId");
            let expected = super::GetProcAddress(k32, c"GetCurrentProcessId".as_ptr() as *const u8).unwrap() as usize;
            assert_eq!(*slot, expected);
        }
    }

    /// The names and ordinals the DLL at `path` exports, read from its file.
    fn exports(path: &std::path::Path) -> Vec<(String, u32)> {
        let file = std::fs::read(path).unwrap();
        let image = eu4_harmony_analysis::PeImage::from_file(file).unwrap();
        image.exports().into_iter().map(|e| (e.name, e.ordinal)).collect()
    }

    /// The proxy forwards exactly what Windows' own version.dll exports.
    #[test]
    fn the_export_list_is_version_dll_s() {
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let mut real = exports(&std::path::Path::new(&system).join("System32").join("version.dll"));
        real.sort();
        let mut listed: Vec<(String, u32)> = include_str!("../version-exports.txt")
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("# "))
            .map(|l| {
                let mut parts = l.split_whitespace();
                (parts.next().unwrap().to_string(), parts.next().unwrap().parse().unwrap())
            })
            .collect();
        listed.sort();
        assert_eq!(listed, real);
    }

    /// The generated Windows version resource parses through System32's
    /// `VerQueryValueW` with `VS_FIXEDFILEINFO`, `ProductName = "Harmony"`,
    /// the package version, and `VarFileInfo\Translation`.
    #[test]
    fn version_resource_reports_harmony_product_name_and_version() {
        type VerQueryValueW = unsafe extern "system" fn(*const std::ffi::c_void, *const u16, *mut *const std::ffi::c_void, *mut u32) -> i32;

        let res = include_bytes!(concat!(env!("OUT_DIR"), "/version_info.res"));
        // 32-byte empty .res header + 32-byte RT_VERSION resource header.
        let data_size = u32::from_le_bytes(res[32..36].try_into().unwrap()) as usize;
        let raw_block = &res[64..64 + data_size];
        // Copy into a 4-byte-aligned buffer as VerQueryValueW expects DWORD alignment
        // and returns pointers directly into the block.
        let mut aligned = vec![0u32; data_size.div_ceil(4)];
        unsafe {
            std::ptr::copy_nonoverlapping(raw_block.as_ptr(), aligned.as_mut_ptr().cast::<u8>(), data_size);
        }

        let module = super::forward_module();
        assert!(!module.is_null());
        let query: VerQueryValueW = unsafe {
            let proc = super::GetProcAddress(module, c"VerQueryValueW".as_ptr() as *const u8).expect("System32 version.dll exports VerQueryValueW");
            std::mem::transmute(proc)
        };

        let query_raw = |sub_block: &str| -> (*const std::ffi::c_void, usize) {
            let sub_w: Vec<u16> = sub_block.encode_utf16().chain([0]).collect();
            let mut ptr: *const std::ffi::c_void = std::ptr::null();
            let mut len: u32 = 0;
            let ok = unsafe { query(aligned.as_ptr().cast(), sub_w.as_ptr(), &mut ptr, &mut len) };
            assert_ne!(ok, 0, "VerQueryValueW failed for {sub_block}");
            assert!(!ptr.is_null() && len > 0);
            (ptr, len as usize)
        };

        let read_string = |sub_block: &str| -> String {
            let (ptr, len) = query_raw(sub_block);
            assert!(ptr.cast::<u16>().is_aligned(), "returned UTF-16 pointer for {sub_block} must be aligned");
            let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), len) };
            let trimmed = slice.strip_suffix(&[0]).expect("version string is NUL-terminated");
            String::from_utf16(trimmed).unwrap()
        };

        // Root VS_FIXEDFILEINFO (13 DWORDs = 52 bytes).
        let (fixed_ptr, fixed_len) = query_raw(r"\");
        assert_eq!(fixed_len, 52);
        assert!(fixed_ptr.cast::<u32>().is_aligned());
        let fixed = unsafe { std::slice::from_raw_parts(fixed_ptr.cast::<u32>(), 13) };
        assert_eq!(fixed[0], 0xFEEF_04BD); // dwSignature
        assert_eq!(fixed[9], 0x0000_0002); // dwFileType == VFT_DLL

        assert_eq!(read_string(r"\StringFileInfo\040904B0\ProductName"), "Harmony");
        assert_eq!(read_string(r"\StringFileInfo\040904B0\ProductVersion"), super::PROXY_VERSION);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\FileVersion"), super::PROXY_VERSION);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\OriginalFilename"), "version.dll");
        assert_eq!(read_string(r"\StringFileInfo\040904B0\ProxyRevision"), super::PROXY_REVISION.to_string());

        // VarFileInfo\Translation: 4 bytes holding [en-US 0x0409, Unicode 0x04B0].
        let (tr_ptr, tr_len) = query_raw(r"\VarFileInfo\Translation");
        assert_eq!(tr_len, 4);
        assert!(tr_ptr.cast::<u16>().is_aligned());
        let tr = unsafe { std::slice::from_raw_parts(tr_ptr.cast::<u16>(), 2) };
        assert_eq!(tr, &[0x0409, 0x04B0]);
    }
}

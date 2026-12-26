//! Interoperability between Harmony's `version.dll` proxy and peer
//! `version.dll` loaders following the shared
//! `version.dll.<lowercase ProductName>` convention.
//!
//! Reads Windows `VS_VERSION_INFO` metadata dynamically through System32's
//! `version.dll` so crates linked into Harmony's own `version.dll` proxy never
//! statically import `VERSION.dll`.
use std::{
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::HMODULE,
    System::{
        LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH},
        SystemInformation::GetSystemDirectoryW,
    },
};

/// Harmony's own Windows version-resource `ProductName`.
pub const HARMONY_PRODUCT_NAME: &str = "Harmony";

/// Filename used when Harmony's `version.dll` is moved aside in favor of
/// another loader in the game folder.
pub const HARMONY_BACKUP_NAME: &str = "version.dll.harmony";

const PROXY_PREFIX: &str = "version.dll.";
const MAX_PRODUCT_LEN: usize = 64;

static NEXT_STAMP: AtomicU64 = AtomicU64::new(0);

/// Another `version.dll` loader backed up beside `eu4.exe` as
/// `version.dll.<id>` whose Windows version resource `ProductName` matches
/// `<id>` case-insensitively.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerLoader {
    /// Display name from the DLL's Windows version resource (`ProductName`).
    pub product_name: String,
    /// Canonical lowercase identifier used in `version.dll.<id>` and persisted
    /// dismissal state.
    pub id: String,
    /// File name inside the game folder (`version.dll.<id>`).
    pub file_name: String,
    /// Full path to the backup file inside the game folder.
    pub path: PathBuf,
}

/// Returns whether `product_name` identifies Harmony itself.
pub fn is_harmony_product(product_name: &str) -> bool {
    product_name.trim().eq_ignore_ascii_case(HARMONY_PRODUCT_NAME)
}

/// Canonical lowercase identifier for a non-Harmony loader `product_name`,
/// rejecting empty, overly long, reserved, or non-filename-safe names.
pub fn peer_id(product_name: &str) -> Option<String> {
    let trimmed = product_name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PRODUCT_LEN {
        return None;
    }
    if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return None;
    }
    if !trimmed.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "harmony" | "bak") || lower.starts_with("old-") || lower.starts_with("new-") {
        return None;
    }
    Some(lower)
}

/// Backup file name (`version.dll.<lowercase ProductName>`) for a non-Harmony
/// loader `product_name`.
pub fn backup_filename(product_name: &str) -> Option<String> {
    peer_id(product_name).map(|id| format!("{PROXY_PREFIX}{id}"))
}

/// Whether `path` is a regular file (not a directory, symlink, or reparse point).
pub fn is_plain_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = meta.file_type().is_symlink();
    meta.is_file() && !reparse
}

type GetFileVersionInfoSizeW = unsafe extern "system" fn(*const u16, *mut u32) -> u32;
type GetFileVersionInfoW = unsafe extern "system" fn(*const u16, u32, u32, *mut c_void) -> i32;
type VerQueryValueW = unsafe extern "system" fn(*const c_void, *const u16, *mut *const c_void, *mut u32) -> i32;

struct VersionApi {
    get_size: GetFileVersionInfoSizeW,
    get_info: GetFileVersionInfoW,
    query_value: VerQueryValueW,
}

fn version_api() -> Option<&'static VersionApi> {
    static API: OnceLock<Option<VersionApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let mut buf = [0u16; 512];
        let n = GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        let mut path = buf[..n].to_vec();
        path.extend("\\version.dll\0".encode_utf16());
        let module: HMODULE = LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        if module.is_null() {
            return None;
        }
        let get_size = GetProcAddress(module, c"GetFileVersionInfoSizeW".as_ptr() as *const u8)?;
        let get_info = GetProcAddress(module, c"GetFileVersionInfoW".as_ptr() as *const u8)?;
        let query_value = GetProcAddress(module, c"VerQueryValueW".as_ptr() as *const u8)?;
        type RawProc = unsafe extern "system" fn() -> isize;
        Some(VersionApi {
            get_size: std::mem::transmute::<RawProc, GetFileVersionInfoSizeW>(get_size),
            get_info: std::mem::transmute::<RawProc, GetFileVersionInfoW>(get_info),
            query_value: std::mem::transmute::<RawProc, VerQueryValueW>(query_value),
        })
    })
    .as_ref()
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn sub_slice_in_block(block: &[u32], ptr: *const c_void, byte_len: usize) -> bool {
    let range = block.as_ptr_range();
    let start = range.start as usize;
    let end = range.end as usize;
    let addr = ptr as usize;
    addr >= start && addr <= end && byte_len <= end - addr
}

fn query_string(api: &VersionApi, block: &[u32], sub_block: &str) -> Option<String> {
    let sub_w = wide_nul(sub_block);
    let mut ptr: *const c_void = std::ptr::null();
    let mut len: u32 = 0;
    let ok = unsafe { (api.query_value)(block.as_ptr().cast(), sub_w.as_ptr(), &mut ptr, &mut len) };
    let units = len as usize;
    let byte_len = units.checked_mul(2)?;
    if ok == 0 || ptr.is_null() || units == 0 || !ptr.cast::<u16>().is_aligned() || !sub_slice_in_block(block, ptr, byte_len) {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), units) };
    let end = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
    let value = String::from_utf16(&slice[..end]).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Reads the trimmed `StringFileInfo` entry `key` from `path`'s Windows
/// `VS_VERSION_INFO` resource, checking every declared `\VarFileInfo\Translation`
/// table first and falling back to English-US Unicode (`040904B0`).
pub fn read_version_string(path: &Path, key: &str) -> Option<String> {
    if !is_plain_file(path) {
        return None;
    }
    // Always pass an absolute path so GetFileVersionInfoW never falls back to
    // Win32's DLL search order (which would read System32\version.dll for a
    // bare "version.dll" filename).
    let abs = std::path::absolute(path).ok()?;
    let api = version_api()?;
    let path_w = wide_path(&abs);
    let mut handle = 0u32;
    let size = unsafe { (api.get_size)(path_w.as_ptr(), &mut handle) } as usize;
    if size == 0 {
        return None;
    }
    let mut block = vec![0u32; size.div_ceil(4)];
    let ok = unsafe { (api.get_info)(path_w.as_ptr(), 0, size as u32, block.as_mut_ptr().cast()) };
    if ok == 0 {
        return None;
    }

    // Try every language/codepage declared in \VarFileInfo\Translation first.
    let tr_key = wide_nul(r"\VarFileInfo\Translation");
    let mut tr_ptr: *const c_void = std::ptr::null();
    let mut tr_bytes: u32 = 0;
    if unsafe { (api.query_value)(block.as_ptr().cast(), tr_key.as_ptr(), &mut tr_ptr, &mut tr_bytes) } != 0
        && !tr_ptr.is_null()
        && tr_bytes >= 4
        && tr_ptr.cast::<u16>().is_aligned()
        && sub_slice_in_block(&block, tr_ptr, tr_bytes as usize)
    {
        let pairs = unsafe { std::slice::from_raw_parts(tr_ptr.cast::<u16>(), (tr_bytes as usize) / 2) };
        for chunk in pairs.chunks_exact(2) {
            let sub = format!(r"\StringFileInfo\{:04X}{:04X}\{key}", chunk[0], chunk[1]);
            if let Some(value) = query_string(api, &block, &sub) {
                return Some(value);
            }
        }
    }

    query_string(api, &block, &format!(r"\StringFileInfo\040904B0\{key}"))
}

/// Reads the trimmed `ProductName` from `path`'s Windows `VS_VERSION_INFO`
/// resource.
pub fn read_product_name(path: &Path) -> Option<String> {
    read_version_string(path, "ProductName")
}

/// Reads Harmony's independent `ProxyRevision` integer from `path`'s Windows
/// `VS_VERSION_INFO` resource. Older Harmony proxies (1.4.2 and earlier) omit
/// this entry and return `None` (treated as revision `0` during sync).
pub fn read_proxy_revision(path: &Path) -> Option<u32> {
    read_version_string(path, "ProxyRevision")?.parse::<u32>().ok()
}

/// Returns whether `path` belongs to Harmony, checking either its Windows
/// `ProductName` or its legacy `eu4_harmony_bootstrap` marker (for proxies
/// shipped before 1.3.5).
pub fn is_harmony_proxy_file(path: &Path) -> bool {
    if !is_plain_file(path) {
        return false;
    }
    if read_product_name(path).is_some_and(|name| is_harmony_product(&name)) {
        return true;
    }
    fs::read(path).is_ok_and(|bytes| crate::is_harmony_proxy(&bytes))
}

/// If `path` is a non-Harmony `version.dll` with a valid `ProductName`, returns
/// `(product_name, "version.dll.<lowercase ProductName>")` for backing it up.
pub fn backup_target_for_foreign(path: &Path) -> Option<(String, String)> {
    if !is_plain_file(path) {
        return None;
    }
    let product_name = read_product_name(path)?;
    if is_harmony_product(&product_name) {
        return None;
    }
    let file_name = backup_filename(&product_name)?;
    // Guard against pre-1.3.5 Harmony proxies that lacked a Harmony ProductName
    // but still carry Harmony's bootstrap marker.
    if fs::read(path).is_ok_and(|bytes| crate::is_harmony_proxy(&bytes)) {
        return None;
    }
    Some((product_name, file_name))
}

/// Discovers peer loaders backed up directly inside `game_dir` as
/// `version.dll.<lowercase ProductName>` whose Windows `ProductName` matches
/// the filename suffix. Results are sorted and deduplicated by canonical `id`.
pub fn discover(game_dir: &Path) -> Vec<PeerLoader> {
    let Ok(entries) = fs::read_dir(game_dir) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        let lower = name.to_ascii_lowercase();
        let Some(suffix) = lower.strip_prefix(PROXY_PREFIX) else { continue };
        if suffix.is_empty() || matches!(suffix, "harmony" | "bak") || suffix.starts_with("old-") || suffix.starts_with("new-") {
            continue;
        }
        let path = entry.path();
        if !is_plain_file(&path) {
            continue;
        }
        let Some(product_name) = read_product_name(&path) else { continue };
        let Some(id) = peer_id(&product_name) else { continue };
        if id != suffix {
            continue;
        }
        let file_name = format!("{PROXY_PREFIX}{id}");
        found.push(PeerLoader { product_name, id, file_name, path });
    }
    found.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.path.cmp(&b.path)));
    found.dedup_by(|a, b| a.id == b.id);
    found
}

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..10 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < 10 {
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
        }
    }
    Err(last_err.expect("at least one attempt"))
}

/// Atomically switches `<game_dir>\version.dll` from Harmony to `peer`:
///
/// 1. Verifies `<game_dir>\version.dll` belongs to Harmony and `peer`'s backup
///    file still exists with matching `ProductName`.
/// 2. If `version.dll.harmony` already exists and belongs to Harmony, moves it
///    aside to a temporary `version.dll.old-*` name so it can be restored on
///    failure (and cleaned up on success or next Harmony launch).
/// 3. Renames the active (possibly mapped) `version.dll` to
///    `version.dll.harmony`.
/// 4. Renames `version.dll.<peer.id>` into `version.dll`, rolling back cleanly
///    on failure so the game folder is never left without a `version.dll`.
pub fn swap_to_peer(game_dir: &Path, peer: &PeerLoader) -> Result<(), String> {
    let active = game_dir.join("version.dll");
    if !is_harmony_proxy_file(&active) {
        return Err(format!("{} is not Harmony's version.dll; refusing to replace it", active.display()));
    }
    let expected_name = backup_filename(&peer.product_name).ok_or_else(|| format!("invalid peer loader name {:?}", peer.product_name))?;
    // Honor the on-disk filename casing from `peer.path` when it sits directly
    // inside `game_dir` (for case-sensitive NTFS directories), falling back to
    // the canonical lowercase filename.
    let peer_path = if peer.path.parent().is_some_and(|p| p == game_dir)
        && peer.path.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&expected_name))
    {
        peer.path.clone()
    } else {
        game_dir.join(&expected_name)
    };
    if !is_plain_file(&peer_path) {
        return Err(format!("backup loader {} is missing", peer_path.display()));
    }
    let actual_name = read_product_name(&peer_path).ok_or_else(|| format!("{} has no Windows ProductName", peer_path.display()))?;
    if peer_id(&actual_name).as_deref() != Some(peer.id.as_str()) {
        return Err(format!("{} reports ProductName {:?}, expected {:?}", peer_path.display(), actual_name, peer.product_name));
    }

    let harmony_backup = game_dir.join(HARMONY_BACKUP_NAME);
    let mut displaced_backup: Option<PathBuf> = None;
    if fs::symlink_metadata(&harmony_backup).is_ok() {
        if !is_harmony_proxy_file(&harmony_backup) {
            return Err(format!("{} exists and does not belong to Harmony; refusing to overwrite it", harmony_backup.display()));
        }
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let seq = NEXT_STAMP.fetch_add(1, Ordering::Relaxed);
        let temp = game_dir.join(format!("{}{}-{nanos}-{seq}", crate::OLD_PROXY_PREFIX, std::process::id()));
        rename_with_retry(&harmony_backup, &temp).map_err(|e| format!("cannot move previous {} aside: {e}", harmony_backup.display()))?;
        displaced_backup = Some(temp);
    }

    if let Err(e) = rename_with_retry(&active, &harmony_backup) {
        if let Some(temp) = displaced_backup {
            let _ = rename_with_retry(&temp, &harmony_backup);
        }
        return Err(format!("cannot move {} to {}: {e}", active.display(), harmony_backup.display()));
    }

    if let Err(e) = rename_with_retry(&peer_path, &active) {
        let rollback = match rename_with_retry(&harmony_backup, &active) {
            Ok(()) => {
                if let Some(temp) = displaced_backup {
                    let _ = rename_with_retry(&temp, &harmony_backup);
                }
                "restored Harmony's version.dll".to_string()
            }
            Err(rb) => format!("and could not restore Harmony's version.dll: {rb}"),
        };
        return Err(format!("cannot activate {}: {e} ({rollback})", peer_path.display()));
    }

    if let Some(temp) = displaced_backup {
        let _ = fs::remove_file(temp);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows_sys::Win32::{
        Foundation::FreeLibrary,
        System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_IMAGE_RESOURCE},
    };

    fn scratch(name: &str) -> PathBuf {
        let seq = NEXT_STAMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("eu4h-peer-loaders-{name}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn system_version_dll() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32").join("version.dll")
    }

    /// Patches the UTF-16LE `"ProductName"` value inside a copy of System32's
    /// `version.dll` (whose value is `"Microsoft® Windows® Operating System"`)
    /// to `new_name` in place (padding with NULs) so Windows' `GetFileVersionInfoW`
    /// returns `new_name` without invoking any external resource compiler.
    fn fake_dll_with_product_name(new_name: &str, harmony_marker: bool) -> Vec<u8> {
        let mut bytes = fs::read(system_version_dll()).unwrap();
        let original = read_product_name(&system_version_dll()).expect("System32 version.dll has ProductName");
        let orig_u16: Vec<u16> = original.encode_utf16().collect();
        let orig_bytes: Vec<u8> = orig_u16.iter().flat_map(|u| u.to_le_bytes()).collect();
        let new_u16: Vec<u16> = new_name.encode_utf16().collect();
        assert!(new_u16.len() <= orig_u16.len(), "test ProductName {new_name:?} longer than System32 ProductName");
        let pos = bytes.windows(orig_bytes.len()).position(|w| w == orig_bytes.as_slice()).expect("ProductName UTF-16LE bytes present in System32 version.dll");
        for i in 0..orig_u16.len() {
            let unit = new_u16.get(i).copied().unwrap_or(0);
            bytes[pos + i * 2..pos + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        if harmony_marker {
            bytes.extend_from_slice(b"eu4_harmony_bootstrap");
        }
        bytes
    }

    #[test]
    fn peer_id_and_backup_filename_validate_names_and_reject_reserved() {
        assert_eq!(peer_id("Alpha").as_deref(), Some("alpha"));
        assert_eq!(peer_id("  Peer_Loader-2  ").as_deref(), Some("peer_loader-2"));
        assert_eq!(backup_filename("Alpha").as_deref(), Some("version.dll.alpha"));

        for rejected in ["", "   ", "Harmony", "harmony", "bak", "BAK", "old-123", "new-1", "a b", "../evil", "foo.bar", "---", "___"] {
            assert_eq!(peer_id(rejected), None, "expected {rejected:?} to be rejected");
            assert_eq!(backup_filename(rejected), None);
        }
        assert_eq!(peer_id(&"a".repeat(MAX_PRODUCT_LEN)).as_deref(), Some("a".repeat(MAX_PRODUCT_LEN).as_str()));
        assert_eq!(peer_id(&"a".repeat(MAX_PRODUCT_LEN + 1)), None);
        assert!(is_harmony_product("Harmony"));
        assert!(is_harmony_product(" harmony "));
        assert!(!is_harmony_product("Alpha"));
    }

    #[test]
    fn read_product_name_reads_system_and_patched_dlls() {
        let root = scratch("product-name");
        let sys_name = read_product_name(&system_version_dll()).expect("System32 version.dll has ProductName");
        assert!(!sys_name.is_empty());

        let alpha = root.join("version.dll.alpha");
        fs::write(&alpha, fake_dll_with_product_name("Alpha", false)).unwrap();
        assert_eq!(read_product_name(&alpha).as_deref(), Some("Alpha"));

        let plain = root.join("plain.bin");
        fs::write(&plain, b"not a PE file").unwrap();
        assert_eq!(read_product_name(&plain), None);
        assert_eq!(read_product_name(&root.join("missing.dll")), None);
        assert!(read_version_string(&system_version_dll(), "FileVersion").is_some());
        assert_eq!(read_proxy_revision(&system_version_dll()), None);
        assert_eq!(read_proxy_revision(&plain), None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn discover_finds_only_matching_peer_loader_backups_sorted_by_id() {
        let root = scratch("discover");
        fs::write(root.join("version.dll"), fake_dll_with_product_name("Harmony", true)).unwrap();
        fs::write(root.join("version.dll.harmony"), fake_dll_with_product_name("Harmony", true)).unwrap();
        fs::write(root.join("version.dll.bak"), fake_dll_with_product_name("Alpha", false)).unwrap();
        fs::write(root.join("version.dll.old-1"), fake_dll_with_product_name("Alpha", false)).unwrap();
        fs::write(root.join("version.dll.new-1"), fake_dll_with_product_name("Alpha", false)).unwrap();
        // Mismatched suffix vs ProductName must be ignored.
        fs::write(root.join("version.dll.other"), fake_dll_with_product_name("Alpha", false)).unwrap();
        // Non-PE junk must be ignored.
        fs::write(root.join("version.dll.junk"), b"not a dll").unwrap();
        // Valid peers (mixed case filename on Windows still matches).
        fs::write(root.join("version.dll.Zeta"), fake_dll_with_product_name("Zeta", false)).unwrap();
        fs::write(root.join("version.dll.alpha"), fake_dll_with_product_name("Alpha", false)).unwrap();

        let peers = discover(&root);
        let ids: Vec<(&str, &str, &str)> = peers.iter().map(|p| (p.id.as_str(), p.product_name.as_str(), p.file_name.as_str())).collect();
        assert_eq!(ids, vec![("alpha", "Alpha", "version.dll.alpha"), ("zeta", "Zeta", "version.dll.zeta")]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn swap_to_peer_replaces_mapped_harmony_proxy_and_replaces_stale_harmony_backup() {
        let root = scratch("swap");
        let harmony_v2 = fake_dll_with_product_name("Harmony", true);
        let harmony_v1 = fake_dll_with_product_name("Harmony", true);
        let alpha = fake_dll_with_product_name("Alpha", false);

        fs::write(root.join("version.dll"), &harmony_v2).unwrap();
        fs::write(root.join("version.dll.harmony"), &harmony_v1).unwrap();
        fs::write(root.join("version.dll.alpha"), &alpha).unwrap();

        let peers = discover(&root);
        assert_eq!(peers.len(), 1);

        // Map the active version.dll to verify rename works while loaded by eu4.exe.
        let active_w = wide_path(&root.join("version.dll"));
        let mapped = unsafe { LoadLibraryExW(active_w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_IMAGE_RESOURCE) };
        assert!(!mapped.is_null());

        swap_to_peer(&root, &peers[0]).expect("swap succeeds while active proxy is mapped");
        unsafe { FreeLibrary(mapped) };

        assert_eq!(read_product_name(&root.join("version.dll")).as_deref(), Some("Alpha"));
        assert_eq!(fs::read(root.join("version.dll")).unwrap(), alpha);
        assert!(is_harmony_proxy_file(&root.join("version.dll.harmony")));
        assert_eq!(fs::read(root.join("version.dll.harmony")).unwrap(), harmony_v2);
        assert!(!root.join("version.dll.alpha").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn swap_to_peer_refuses_foreign_active_or_foreign_harmony_backup() {
        let root = scratch("refuse");
        let harmony = fake_dll_with_product_name("Harmony", true);
        let alpha = fake_dll_with_product_name("Alpha", false);

        // Foreign active version.dll is refused.
        fs::write(root.join("version.dll"), &alpha).unwrap();
        fs::write(root.join("version.dll.alpha"), &alpha).unwrap();
        let peer = discover(&root).pop().unwrap();
        assert!(swap_to_peer(&root, &peer).is_err());

        // Foreign version.dll.harmony is never overwritten.
        fs::write(root.join("version.dll"), &harmony).unwrap();
        fs::write(root.join("version.dll.harmony"), &alpha).unwrap();
        assert!(swap_to_peer(&root, &peer).is_err());
        assert_eq!(fs::read(root.join("version.dll")).unwrap(), harmony);
        assert_eq!(fs::read(root.join("version.dll.harmony")).unwrap(), alpha);
        assert_eq!(fs::read(root.join("version.dll.alpha")).unwrap(), alpha);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn backup_target_for_foreign_distinguishes_peer_harmony_and_unlabeled_dlls() {
        let root = scratch("foreign-target");
        let harmony = root.join("h.dll");
        let alpha = root.join("a.dll");
        let unlabeled = root.join("u.dll");
        fs::write(&harmony, fake_dll_with_product_name("Harmony", true)).unwrap();
        fs::write(&alpha, fake_dll_with_product_name("Alpha", false)).unwrap();
        fs::write(&unlabeled, b"legacy patch without version resource").unwrap();

        assert_eq!(backup_target_for_foreign(&harmony), None);
        assert_eq!(backup_target_for_foreign(&alpha), Some(("Alpha".into(), "version.dll.alpha".into())));
        assert_eq!(backup_target_for_foreign(&unlabeled), None);
        let _ = fs::remove_dir_all(root);
    }
}

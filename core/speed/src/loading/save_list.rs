//! Speed up save-game list population (`0x112efa0` main menu, `0x1172e30`
//! in-game load menu) across four bottlenecks:
//!
//! 1. **Single-pass directory scan (`0x1716dd0` + `0x113b990`)**:
//!    Replaces PhysFS's `PHYSFS_enumerateFiles` + per-entry `PHYSFS_isDirectory`
//!    in `0x1716dd0` (`EnumSubdirs`) and per-comparison `PHYSFS_getLastModTime`
//!    in `0x113b990` (`SortByMtime`) with one `FindFirstFileW` pass per
//!    save-list refresh, sharing `(FILETIME, file_size)` and ASCII subdirs
//!    between both functions.
//! 2. **Parallel worker-pool `meta` pre-extraction + process-wide cache**:
//!    After `0x113b990` sorts the save list, cache-missed local saves are
//!    opened in parallel on `crate::loading::pool()` to extract either the ZIP
//!    `"meta"` entry (validated against local/central headers and CRC-32) or a
//!    plain-text header prefix up to the first top-level stop marker
//!    (`start_date=` or `checksum=`), keyed by
//!    `(normalized_path, file_size, ft_low, ft_high)`.
//! 3. **Cached entry load & `SetFileAttributesA` bypass (`0x11bfbc0`)**:
//!    Skips the redundant `0x15ccef0` (`SetFileAttributesA`) call on virtual
//!    paths at `0x11bfbe8` and feeds cached `meta` bytes directly into
//!    `0x11bf350` (`ParseMetaAndCheckCompat`) through a borrowed
//!    `CMemoryStream`, bypassing `PHYSFS_openRead`, the 128 KiB file buffer,
//!    the `"PK"` probe, `0x5cd120`, `PHYSFS_fileLength`, and `PHYSFS_close`.
//!    Any corrupt, uncached, or unexpectedly truncated entry falls back cleanly
//!    to the native path at `0x11bfbfc`.
//! 4. **Batched `CListBox::AddItem` layout (`0x112efa0` & `0x1172e30`)**:
//!    Passes `update = 0` to `CListBox::AddItem` (`0x152e910`) inside both
//!    local save-list loops and flushes `vslot(listbox, 0xd8)` (`0x1531850`)
//!    once after all rows are added, turning `O(N^2)` layout work into `O(N)`.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_base::zip::{crc32, directory, inflate, DEFLATED, LOCAL, STORED};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::objects::MemoryStream;
use eu4_harmony_core_native::physfs::{self, find_plain_meta_stop};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString, OsString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindFirstFileW, FindNextFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, WIN32_FIND_DATAW,
};

const POPULATE_LOCAL_SAVES: usize = 0x112efa0;
const MAIN_MENU_ADD_ITEM_UPDATE: usize = 0x112f520;
const IN_GAME_POPULATE_SAVES: usize = 0x1172e30;
const IN_GAME_ADD_ITEM_UPDATE: usize = 0x1173a19;
const IN_GAME_LOCAL_FLUSH: usize = 0x1173a67;
const IN_GAME_FLUSH_NEXT: usize = 0x1173e0e;
const IN_GAME_LISTBOX_OFFSET: usize = 0x58;
const IN_GAME_VEC_OFFSET: usize = 0x20;
const IN_GAME_DIR_NAME_OFFSET: usize = 0x88;

const ENUM_SUBDIRS: usize = 0x1716dd0;
const SORT_BY_MTIME: usize = 0x113b990;
const PHYSFS_GET_LAST_MOD_TIME: usize = 0x19f7270;
const FILETIME_TO_MODTIME: usize = 0x1a05220;

const VEC_DESTROY: usize = 0x94e60;
const VEC_CLEAR: usize = 0x215610;

const LOAD_ENTRY_SETATTR: usize = 0x11bfbe8;
const LOAD_ENTRY_FALLBACK: usize = 0x11bfbfc;
const LOAD_ENTRY_HIT: usize = 0x11bfd6e;
const PARSE_META_AND_COMPAT: usize = 0x11bf350;
const ENTRY_PATH_OFFSET: usize = 0x260;
const LOAD_ENTRY_MISSING_MODS_RSP: usize = 0x40;
const LOAD_ENTRY_MISSING_DLCS_RSP: usize = 0x58;
const LOAD_ENTRY_STREAM0_RSP: usize = 0x78;
const LOAD_ENTRY_STREAM1_RSP: usize = 0x80;
const LOAD_ENTRY_STREAM2_RSP: usize = 0x88;
const LOAD_ENTRY_STREAM3_RSP: usize = 0x90;
const LOAD_ENTRY_STREAM_NAME_RSP: usize = 0x118;
const LOAD_ENTRY_FILE_HOLDER_RSP: usize = 0x138;

const LISTBOX_UPDATE_SLOT: usize = 0xd8;

const META_MAX_BYTES: usize = 8 * 1024 * 1024;
const META_CACHE_MAX_ENTRIES: usize = 4096;
const META_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const INITIAL_READ_BYTES: usize = 16 * 1024;
const PLAIN_CHUNK_BYTES: usize = 64 * 1024;
const ZIP_TAIL_BYTES: usize = 4096;
const POOL_TIMEOUT: Duration = Duration::from_secs(30);

type EnumSubdirsFn = unsafe extern "C" fn(*const c_char, usize);
type SortByMtime = unsafe extern "C" fn(usize, usize);
type GetLastModTime = unsafe extern "C" fn(*const c_char) -> i64;
type FileTimeToModTime = unsafe extern "C" fn(*const FILETIME) -> i64;
type VecDestroyFn = unsafe extern "C" fn(usize);
type VecClearFn = unsafe extern "C" fn(usize);
type ParseMetaAndCompatFn = unsafe extern "C" fn(usize, usize, usize, usize) -> u8;

static ORIGINAL_ENUM_SUBDIRS: Function<EnumSubdirsFn> = Function::new();
static ORIGINAL_SORT: Function<SortByMtime> = Function::new();
static GET_LAST_MOD_TIME_FN: Function<GetLastModTime> = Function::new();
static FILETIME_TO_MODTIME_FN: Function<FileTimeToModTime> = Function::new();
static VEC_DESTROY_FN: Function<VecDestroyFn> = Function::new();
static VEC_CLEAR_FN: Function<VecClearFn> = Function::new();
static PARSE_META_AND_COMPAT_FN: Function<ParseMetaAndCompatFn> = Function::new();

static USER_DIR: OnceLock<PathBuf> = OnceLock::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("save-list-sort", "loading", points, true);

pub fn set_user_dir(user_dir: &Path) {
    let _ = USER_DIR.set(user_dir.to_path_buf());
}

fn points() -> Vec<Point> {
    vec![
        Point::observe(
            POPULATE_LOCAL_SAVES,
            "48 89 5c 24 20 48 89 54 24 10 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 d9 48 81 ec f0 00 00 00 48 8b fa",
            "main-menu local save list refresh scope and layout flush",
            2,
            Some(before_main_menu_local_list),
            Some(after_main_menu_local_list),
        ),
        Point::keep(0x112f519usize, "48 8b 4d 6f 48 8b 01", "main-menu save list CListBox::AddItem call"),
        Point::write(MAIN_MENU_ADD_ITEM_UPDATE, "41 b0 01", "defer CListBox layout inside main-menu save list loop", "41 b0 00"),
        Point::observe(
            IN_GAME_POPULATE_SAVES,
            "88 54 24 10 55 53 56 57 41 54 41 55 41 56 41 57 b8 58 11 00 00 e8 a6 09 8c 00 48 2b e0 48 8d 6c 24 30 0f 29",
            "in-game save list refresh scope",
            2,
            Some(before_in_game_list),
            Some(after_in_game_list),
        ),
        Point::keep(0x1173a12usize, "48 8b 4d 58 48 8b 01", "in-game save list CListBox stack slot").uses(&[IN_GAME_LISTBOX_OFFSET]),
        Point::write(IN_GAME_ADD_ITEM_UPDATE, "41 b0 01", "defer CListBox layout inside in-game local save list loop", "41 b0 00"),
        Point::mid_hook(
            IN_GAME_LOCAL_FLUSH,
            "48 8d 4d 20 e8 f0 13 f2 fe 90 48 8d 8d 88 00 00 00 e9 91 03 00 00",
            "flush deferred CListBox layout at end of in-game local save loop",
            &IN_GAME_LOCAL_FLUSH_HOOK,
        )
        .uses(&[IN_GAME_VEC_OFFSET, IN_GAME_DIR_NAME_OFFSET]),
        Point::keep(IN_GAME_FLUSH_NEXT, "e8 4d 18 f2 fe 80 bd 78 11 00 00 00 74 2f 48 8b 4d 58", "in-game save list cleanup and scrollbar restore"),
        Point::keep(0x152eadausize, "45 84 e4 74 0c 48 8b 06 48 8b ce ff 90 d8 00 00 00", "CListBox::AddItem update layout vtable slot")
            .uses(&[LISTBOX_UPDATE_SLOT]),
        Point::replace(
            ENUM_SUBDIRS,
            "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55 41 54 41 55 41 56 41 57 48 8d 6c 24 90 48 81 ec 70 01 00 00",
            "enumerate save subdirectories in a single directory scan",
            enum_subdirs as EnumSubdirsFn,
            &ORIGINAL_ENUM_SUBDIRS,
        ),
        Point::replace(
            SORT_BY_MTIME,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 b8 40 10 00 00 e8 46 7e 8f 00",
            "sort save-game entries by last modification time",
            sort_by_mtime as SortByMtime,
            &ORIGINAL_SORT,
        ),
        Point::keep(
            0x11bfbd0usize,
            "48 81 ec 40 04 00 00 4c 8b f1 45 33 ed 41 8b fd 44 89 ac 24 90 04 00 00",
            "save-list entry frame setup (r14=entry, r13=0, rsp-relative frame)",
        ),
        Point::mid_hook(
            LOAD_ENTRY_SETATTR,
            "48 8b 0d b1 98 18 01 48 8b 01 49 8d 96 60 02 00 00 ff 50 38",
            "bypass SetFileAttributesA and load cached save-list metadata directly",
            &LOAD_ENTRY_HOOK,
        )
        .uses(&[ENTRY_PATH_OFFSET]),
        Point::keep(LOAD_ENTRY_FALLBACK, "45 33 c9 45 33 c0 49 8d 96 60 02 00 00 48 8d 8c 24 00 01 00 00 e8", "save-list entry native CFileStream fallback"),
        Point::keep(
            0x11bfd30usize,
            "4c 8d 4c 24 40 4c 8d 44 24 58 48 8d 54 24 70 49 8b ce e8 09 f6 ff ff 0f b6 d8 48 8b 8c 24 38 01 00 00 48 85 c9 74 14 48 8b 09 e8 61 71 83 00 4c 8b e0 48 85 c0 4d 0f 48 e5 eb 03 45 8b e5",
            "save-list entry metadata parse args, result ebx, and file size r12",
        )
        .uses(&[LOAD_ENTRY_MISSING_MODS_RSP, LOAD_ENTRY_MISSING_DLCS_RSP, LOAD_ENTRY_FILE_HOLDER_RSP]),
        Point::keep(LOAD_ENTRY_HIT, "49 8b 4e 40 48 8b 01 48 8d 15 ac fa b9 00 ff 90 c8 00 00 00", "save-list entry UI population after metadata parse"),
        Point::keep(0x11bfe7eusize, "48 8b 4c 24 78 48 85 c9 74 0f 48 8b 01 ba 01 00 00 00 ff 10", "save-list entry teardown stream slot 0")
            .uses(&[LOAD_ENTRY_STREAM0_RSP]),
        Point::keep(0x11bfe97usize, "48 8b 8c 24 80 00 00 00 48 85 c9 74 12", "save-list entry teardown stream slot 1").uses(&[LOAD_ENTRY_STREAM1_RSP]),
        Point::keep(0x11bfeb6usize, "48 8b 8c 24 88 00 00 00 48 85 c9 74 12", "save-list entry teardown stream slot 2").uses(&[LOAD_ENTRY_STREAM2_RSP]),
        Point::keep(0x11bfed5usize, "48 8b 8c 24 90 00 00 00 48 85 c9 74 0b", "save-list entry teardown stream slot 3").uses(&[LOAD_ENTRY_STREAM3_RSP]),
        Point::keep(0x11bfefcusize, "48 8b 9c 24 38 01 00 00 48 85 db 74 34", "save-list entry teardown PhysFS holder").uses(&[LOAD_ENTRY_FILE_HOLDER_RSP]),
        Point::keep(0x11bff4cusize, "48 8d 8c 24 18 01 00 00 e8 07 57 ed fe", "save-list entry teardown CFileStream name").uses(&[LOAD_ENTRY_STREAM_NAME_RSP]),
        Point::keep(
            PARSE_META_AND_COMPAT,
            "48 89 5c 24 10 4c 89 4c 24 20 4c 89 44 24 18 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 d9",
            "parse save metadata and check DLC/mod compatibility",
        )
        .recorded(PARSE_META_AND_COMPAT_FN.slot()),
        Point::keep(PHYSFS_GET_LAST_MOD_TIME, "48 83 ec 58 48 8b 05 3d a4 5c 00 48 33 c4 48 89 44 24 48", "PHYSFS_getLastModTime")
            .recorded(GET_LAST_MOD_TIME_FN.slot()),
        Point::keep(FILETIME_TO_MODTIME, "48 81 ec 38 01 00 00 48 8b 05 8a c4 5b 00 48 33 c4 48 89 84 24 20 01 00 00", "PhysFS FILETIME to Unix timestamp")
            .recorded(FILETIME_TO_MODTIME_FN.slot()),
        Point::keep(VEC_DESTROY, "48 89 5c 24 10 57 48 83 ec 20 48 8b 19 48 8b f9 48 85 db 74 68", "std::vector<std::string> destructor")
            .recorded(VEC_DESTROY_FN.slot()),
        Point::keep(VEC_CLEAR, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48 8b 71 08 48 8b f9", "std::vector<std::string>::clear")
            .recorded(VEC_CLEAR_FN.slot()),
    ]
}

#[derive(Clone, Copy)]
struct ScannedFile {
    ft: FILETIME,
    size: u64,
}

struct ScannedDir {
    virtual_dir: String,
    real_dir: PathBuf,
    subdirs: Vec<String>,
    has_non_ascii_subdir: bool,
    has_reparse_subdir: bool,
    dir_mtimes: HashMap<String, FILETIME>,
    files: HashMap<String, ScannedFile>,
}

#[derive(Clone)]
struct CachedMeta {
    file_size: u64,
    ft_low: u32,
    ft_high: u32,
    bytes: Option<Arc<Vec<u8>>>,
    reached_eof: bool,
}

impl CachedMeta {
    fn matches(&self, scanned: ScannedFile) -> bool {
        self.file_size == scanned.size && self.ft_low == scanned.ft.dwLowDateTime && self.ft_high == scanned.ft.dwHighDateTime
    }

    fn payload_bytes(&self) -> usize {
        self.bytes.as_ref().map_or(0, |b| b.len())
    }
}

#[derive(Default)]
struct MetaCache {
    entries: HashMap<String, CachedMeta>,
    total_bytes: usize,
}

impl MetaCache {
    fn get(&self, key: &str) -> Option<&CachedMeta> {
        self.entries.get(key)
    }

    fn insert_batch(&mut self, items: Vec<(String, CachedMeta)>) {
        let added_bytes: usize = items.iter().map(|(_, v)| v.payload_bytes()).sum();
        if self.entries.len() + items.len() > META_CACHE_MAX_ENTRIES || self.total_bytes.saturating_add(added_bytes) > META_CACHE_MAX_BYTES {
            self.entries.clear();
            self.total_bytes = 0;
        }
        for (k, v) in items {
            let new_len = v.payload_bytes();
            if let Some(old) = self.entries.insert(k, v) {
                self.total_bytes = self.total_bytes.saturating_sub(old.payload_bytes());
            }
            self.total_bytes = self.total_bytes.saturating_add(new_len);
        }
    }
}

static META_CACHE: LazyLock<Mutex<MetaCache>> = LazyLock::new(|| Mutex::new(MetaCache::default()));

thread_local! {
    static IN_SAVE_LIST: Cell<usize> = const { Cell::new(0) };
    static SCANNED_DIR: RefCell<Option<ScannedDir>> = const { RefCell::new(None) };
}

fn before_main_menu_local_list(call: &mut Call) {
    let listbox = call.arg(1);
    call.set_state(listbox);
    IN_SAVE_LIST.with(|n| n.set(n.get() + 1));
    SCANNED_DIR.with(|slot| *slot.borrow_mut() = None);
}

fn after_main_menu_local_list(call: &mut Call) {
    let listbox = call.state();
    flush_listbox(listbox);
    SCANNED_DIR.with(|slot| *slot.borrow_mut() = None);
    IN_SAVE_LIST.with(|n| n.set(n.get().saturating_sub(1)));
}

fn before_in_game_list(_call: &mut Call) {
    IN_SAVE_LIST.with(|n| n.set(n.get() + 1));
    SCANNED_DIR.with(|slot| *slot.borrow_mut() = None);
}

fn after_in_game_list(_call: &mut Call) {
    SCANNED_DIR.with(|slot| *slot.borrow_mut() = None);
    IN_SAVE_LIST.with(|n| n.set(n.get().saturating_sub(1)));
}

fn flush_listbox(listbox: usize) {
    if listbox == 0 {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    if let Ok(update_fn) = m.vslot(listbox, LISTBOX_UPDATE_SLOT) {
        let _ = m.call(update_fn, &[listbox]);
    }
}

fn normalize_virtual_dir(dir: &str) -> &str {
    dir.trim_end_matches('/')
}

fn split_parent_and_name(path: &str) -> Option<(&str, &str)> {
    let pos = path.rfind('/')?;
    let parent = &path[..pos];
    let name = &path[pos + 1..];
    if name.is_empty() {
        return None;
    }
    Some((parent, name))
}

fn safe_relative_dir(base: &Path, virtual_parent: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for part in virtual_parent.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') || part.contains('\\') {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

fn cache_key(virtual_parent: &str, name: &str) -> String {
    let parent_lower = virtual_parent.to_lowercase();
    let name_lower = name.to_lowercase();
    let mut key = String::with_capacity(parent_lower.len() + 1 + name_lower.len());
    key.push_str(&parent_lower);
    key.push('/');
    key.push_str(&name_lower);
    key
}

fn normalize_mount_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// Returns `true` only when `user_dir` is the sole PhysFS directory mount
/// providing `virtual_dir` (no mod or game-folder overlay also contains it).
fn user_dir_owns_virtual_dir(user_dir: &Path, virtual_dir: &str) -> bool {
    let user_norm = normalize_mount_path(&user_dir.to_string_lossy());
    if let Ok(cstr) = CString::new(virtual_dir) {
        if let Some(real) = physfs::real_dir(&cstr) {
            if normalize_mount_path(&real) != user_norm {
                return false;
            }
        }
    }
    for mount in physfs::search_path() {
        if normalize_mount_path(&mount) == user_norm {
            continue;
        }
        let root = Path::new(&mount);
        if root.is_dir() && safe_relative_dir(root, virtual_dir).is_some_and(|p| p.exists()) {
            return false;
        }
    }
    true
}

/// Scans `real_dir` once via `FindFirstFileW`, collecting both subdirectories
/// (sorted in byte order matching `PHYSFS_enumerateFiles`) and file metadata
/// (`FILETIME` + 64-bit size).
fn scan_directory(virtual_dir: &str, real_dir: &Path) -> Option<ScannedDir> {
    let mut pattern: Vec<u16> = real_dir.as_os_str().encode_wide().collect();
    if !pattern.ends_with(&[b'\\' as u16]) && !pattern.ends_with(&[b'/' as u16]) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut subdirs = Vec::new();
    let mut has_non_ascii_subdir = false;
    let mut has_reparse_subdir = false;
    let mut dir_mtimes = HashMap::new();
    let mut files = HashMap::new();
    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let is_dir = (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_reparse = (data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        let name = OsString::from_wide(&data.cFileName[..len]);
        match name.to_str() {
            Some("." | "..") => {}
            Some(s) => {
                if is_dir {
                    if is_reparse {
                        has_reparse_subdir = true;
                    }
                    if s.is_ascii() {
                        subdirs.push(s.to_owned());
                    } else {
                        has_non_ascii_subdir = true;
                    }
                    if !is_reparse {
                        dir_mtimes.insert(s.to_lowercase(), data.ftLastWriteTime);
                    }
                } else {
                    let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                    // NTFS file symlinks report their own mtime and size 0; leave them to PhysFS.
                    if !(is_reparse && size == 0) {
                        files.insert(s.to_lowercase(), ScannedFile { ft: data.ftLastWriteTime, size });
                    }
                }
            }
            None => {
                // Unpaired UTF-16 surrogates in a directory name must fall back to native `0x1716dd0`.
                if is_dir {
                    has_non_ascii_subdir = true;
                }
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) } == 0 {
            break;
        }
    }
    unsafe {
        FindClose(handle);
    }
    subdirs.sort();
    Some(ScannedDir {
        virtual_dir: virtual_dir.to_owned(),
        real_dir: real_dir.to_path_buf(),
        subdirs,
        has_non_ascii_subdir,
        has_reparse_subdir,
        dir_mtimes,
        files,
    })
}

unsafe fn read_game_string_vec(vec_ptr: usize) -> Vec<String> {
    let begin = (vec_ptr as *const usize).read();
    let end = ((vec_ptr + 8) as *const usize).read();
    if begin == 0 || end <= begin || !(end - begin).is_multiple_of(game_string::OBJECT) {
        return Vec::new();
    }
    let count = (end - begin) / game_string::OBJECT;
    (0..count).map(|i| String::from_utf8_lossy(game_string::text((begin + i * game_string::OBJECT) as *const u8)).into_owned()).collect()
}

#[called_by_game]
unsafe extern "C" fn enum_subdirs(dir_cstr: *const c_char, out_vec: usize) {
    eu4_harmony_core_base::guarded("save list enum subdirs", || {
        if IN_SAVE_LIST.with(Cell::get) == 0 || dir_cstr.is_null() || out_vec == 0 {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        }
        let Ok(raw_dir) = CStr::from_ptr(dir_cstr).to_str() else {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        };
        let virtual_dir = normalize_virtual_dir(raw_dir);
        let Some(user_dir) = USER_DIR.get() else {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        };
        let Some(real_dir) = safe_relative_dir(user_dir, virtual_dir) else {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        };
        if !user_dir_owns_virtual_dir(user_dir, virtual_dir) {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        }
        let Some(scanned) = scan_directory(virtual_dir, &real_dir) else {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        };
        let can_fast = !scanned.has_non_ascii_subdir && !scanned.has_reparse_subdir;
        let fast_subdirs = can_fast.then(|| scanned.subdirs.clone());
        SCANNED_DIR.with(|slot| *slot.borrow_mut() = Some(scanned));

        let Some(fast_subdirs) = fast_subdirs else {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            return;
        };

        if speed::checked(&SPEED_UP) {
            ORIGINAL_ENUM_SUBDIRS.get()(dir_cstr, out_vec);
            let native = read_game_string_vec(out_vec);
            speed::compared(&SPEED_UP, native == fast_subdirs, || {
                format!("save-list-sort subdirs mismatch for {virtual_dir:?}: fast={fast_subdirs:?} game={native:?}")
            });
            return;
        }

        VEC_CLEAR_FN.get()(out_vec);
        for name in &fast_subdirs {
            game_string::push_to_vector(out_vec, name.as_bytes());
        }
    });
}

unsafe fn physfs_mtime(bytes: &[u8]) -> i64 {
    if let Ok(cstr) = CString::new(bytes) {
        GET_LAST_MOD_TIME_FN.get()(cstr.as_ptr())
    } else {
        -1
    }
}

#[inline]
fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

struct FastZipMetaEntry {
    version_needed: Option<u16>,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    packed: usize,
    unpacked: usize,
    name_len: u16,
    local_offset: u64,
}

/// Fast-path central directory lookup for `"meta"` directly inside the trailing
/// `tail` bytes of a ZIP file (EU4 saves have 3 entries so CD + EOCD is ~190 B).
/// Returns `Ok(Some(entry))` if found, `Ok(None)` if the CD was parsed cleanly
/// and does not contain `"meta"`, or `Err(())` to fall back to `zip::directory`.
fn find_meta_in_zip_tail(tail: &[u8], file_size: u64) -> std::result::Result<Option<FastZipMetaEntry>, ()> {
    const EOCD_SIG: &[u8; 4] = b"PK\x05\x06";
    const CD_SIG: &[u8; 4] = b"PK\x01\x02";
    if tail.len() < 22 {
        return Err(());
    }
    let eocd_pos = tail.windows(4).rposition(|w| w == EOCD_SIG).ok_or(())?;
    if eocd_pos + 22 > tail.len() {
        return Err(());
    }
    let entries = le_u16(tail, eocd_pos + 10);
    let cd_len = le_u32(tail, eocd_pos + 12);
    let cd_off = le_u32(tail, eocd_pos + 16);
    if entries == u16::MAX || cd_len == u32::MAX || cd_off == u32::MAX {
        return Err(());
    }
    let tail_start = file_size.checked_sub(tail.len() as u64).ok_or(())?;
    let cd_start_in_tail = u64::from(cd_off).checked_sub(tail_start).ok_or(())? as usize;
    let cd_end_in_tail = cd_start_in_tail.checked_add(cd_len as usize).ok_or(())?;
    if cd_end_in_tail > tail.len() {
        return Err(());
    }
    let cd = &tail[cd_start_in_tail..cd_end_in_tail];
    let mut at = 0usize;
    for _ in 0..entries {
        if at + 46 > cd.len() || &cd[at..at + 4] != CD_SIG {
            return Err(());
        }
        let version_needed = le_u16(cd, at + 6);
        let flags = le_u16(cd, at + 8);
        let method = le_u16(cd, at + 10);
        let time = le_u16(cd, at + 12);
        let date = le_u16(cd, at + 14);
        let crc = le_u32(cd, at + 16);
        let packed_u32 = le_u32(cd, at + 20);
        let unpacked_u32 = le_u32(cd, at + 24);
        let name_len = le_u16(cd, at + 28);
        let extra_len = le_u16(cd, at + 30);
        let comment_len = le_u16(cd, at + 32);
        let local_u32 = le_u32(cd, at + 42);
        let name_start = at + 46;
        let name_end = name_start + usize::from(name_len);
        let next = name_end + usize::from(extra_len) + usize::from(comment_len);
        if next > cd.len() {
            return Err(());
        }
        if &cd[name_start..name_end] == b"meta" {
            if packed_u32 == u32::MAX || unpacked_u32 == u32::MAX || local_u32 == u32::MAX {
                return Err(());
            }
            return Ok(Some(FastZipMetaEntry {
                version_needed: Some(version_needed),
                flags,
                method,
                time,
                date,
                crc,
                packed: packed_u32 as usize,
                unpacked: unpacked_u32 as usize,
                name_len,
                local_offset: u64::from(local_u32),
            }));
        }
        at = next;
    }
    Ok(None)
}

fn extract_zip_meta(file: &mut File, head: &[u8], file_size: u64) -> Option<Vec<u8>> {
    let tail_len = file_size.min(ZIP_TAIL_BYTES as u64) as usize;
    let tail_buf: Vec<u8>;
    let tail: &[u8] = if file_size <= head.len() as u64 {
        &head[..file_size as usize]
    } else {
        let mut buf = vec![0u8; tail_len];
        file.seek(SeekFrom::Start(file_size - tail_len as u64)).ok()?;
        file.read_exact(&mut buf).ok()?;
        tail_buf = buf;
        &tail_buf
    };

    let entry = match find_meta_in_zip_tail(tail, file_size) {
        Ok(Some(e)) => e,
        Ok(None) => return None,
        Err(()) => {
            let entries = directory(file, META_MAX_BYTES).ok()?;
            let found = entries.into_iter().find(|e| e.name == b"meta")?;
            let name_len = u16::try_from(found.name.len()).ok()?;
            FastZipMetaEntry {
                version_needed: None,
                flags: found.flags,
                method: found.method,
                time: found.time,
                date: found.date,
                crc: found.crc,
                packed: found.packed,
                unpacked: found.unpacked,
                name_len,
                local_offset: found.local,
            }
        }
    };

    // Match native `0x153bce0` / `zip_extract.rs` constraints; fall back on edge cases.
    if (entry.method != STORED && entry.method != DEFLATED) || (entry.flags & 1) != 0 || (entry.flags & 8) != 0 {
        return None;
    }
    if entry.unpacked == 0 || entry.packed > META_MAX_BYTES || entry.unpacked > META_MAX_BYTES {
        return None;
    }
    if (entry.packed as u32 as i32) < 0 || (entry.unpacked as u32 as i32) < 0 {
        return None;
    }

    let local_off = usize::try_from(entry.local_offset).ok()?;
    let header_bytes: [u8; 30] = if local_off.checked_add(30).is_some_and(|end| end <= head.len()) {
        head[local_off..local_off + 30].try_into().ok()?
    } else {
        let mut hdr = [0u8; 30];
        file.seek(SeekFrom::Start(entry.local_offset)).ok()?;
        file.read_exact(&mut hdr).ok()?;
        hdr
    };

    if &header_bytes[..4] != LOCAL {
        return None;
    }
    let local_version = le_u16(&header_bytes, 4);
    let local_flags = le_u16(&header_bytes, 6);
    let local_method = le_u16(&header_bytes, 8);
    let local_time = le_u16(&header_bytes, 10);
    let local_date = le_u16(&header_bytes, 12);
    let local_crc = le_u32(&header_bytes, 14);
    let local_packed = le_u32(&header_bytes, 18);
    let local_unpacked = le_u32(&header_bytes, 22);
    let local_name_len = le_u16(&header_bytes, 26);
    let local_extra_len = le_u16(&header_bytes, 28);

    if entry.version_needed.is_some_and(|v| v != local_version)
        || entry.flags != local_flags
        || entry.method != local_method
        || entry.time != local_time
        || entry.date != local_date
        || entry.name_len != local_name_len
        || entry.crc != local_crc
        || entry.packed as u32 != local_packed
        || entry.unpacked as u32 != local_unpacked
    {
        return None;
    }

    let data_offset = entry.local_offset.checked_add(30 + u64::from(local_name_len) + u64::from(local_extra_len))?;
    let packed_buf: Vec<u8>;
    let packed_slice: &[u8] = if usize::try_from(data_offset).ok().and_then(|o| o.checked_add(entry.packed)).is_some_and(|end| end <= head.len()) {
        let start = data_offset as usize;
        &head[start..start + entry.packed]
    } else {
        let mut buf = vec![0u8; entry.packed];
        file.seek(SeekFrom::Start(data_offset)).ok()?;
        file.read_exact(&mut buf).ok()?;
        packed_buf = buf;
        &packed_buf
    };

    let unpacked = match entry.method {
        STORED => packed_slice.to_vec(),
        DEFLATED => inflate(packed_slice, entry.unpacked).ok()?,
        _ => return None,
    };
    if unpacked.len() != entry.unpacked || crc32(&unpacked) != entry.crc {
        return None;
    }
    Some(unpacked)
}

enum ExtractOutcome {
    Cached {
        bytes: Vec<u8>,
        reached_eof: bool,
    },
    /// Permanent format/corruption reason to use native fallback (safe to cache as `None`).
    Unsupported,
    /// Transient OS I/O error (e.g. sharing violation); do not cache negatively.
    IoError,
}

fn extract_plain_meta(file: &mut File, mut data: Vec<u8>, file_size: u64) -> ExtractOutcome {
    let mut prev_len = 0usize;
    let mut chunk = [0u8; PLAIN_CHUNK_BYTES];
    loop {
        if let Some(stop_end) = find_plain_meta_stop(&data, prev_len) {
            if data.len() - stop_end < 64 {
                let mut tail = [0u8; 64];
                match file.read(&mut tail) {
                    Ok(extra) => {
                        data.extend_from_slice(&tail[..extra]);
                        let reached_eof = extra == 0 || data.len() as u64 >= file_size;
                        return ExtractOutcome::Cached { bytes: data, reached_eof };
                    }
                    Err(_) => return ExtractOutcome::IoError,
                }
            }
            let keep = (stop_end + 64).min(data.len());
            let reached_eof = keep as u64 >= file_size;
            data.truncate(keep);
            return ExtractOutcome::Cached { bytes: data, reached_eof };
        }

        if data.len() as u64 >= file_size {
            return ExtractOutcome::Cached { bytes: data, reached_eof: true };
        }
        let remaining = META_MAX_BYTES.saturating_sub(data.len());
        if remaining == 0 {
            return ExtractOutcome::Unsupported;
        }
        prev_len = data.len();
        let want = chunk.len().min(remaining);
        match file.read(&mut chunk[..want]) {
            Ok(0) => return ExtractOutcome::Cached { bytes: data, reached_eof: true },
            Ok(n) => data.extend_from_slice(&chunk[..n]),
            Err(_) => return ExtractOutcome::IoError,
        }
    }
}

/// Reads and validates a local save file's `meta` bytes directly from disk.
fn extract_meta_from_disk(path: &Path, expected_size: u64) -> ExtractOutcome {
    if expected_size < 6 {
        return ExtractOutcome::Unsupported;
    }
    let Ok(mut file) = File::open(path) else {
        return ExtractOutcome::IoError;
    };
    let want = expected_size.min(INITIAL_READ_BYTES as u64) as usize;
    let mut head = vec![0u8; want];
    let mut filled = 0usize;
    while filled < want {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return ExtractOutcome::IoError,
        }
    }
    head.truncate(filled);
    if head.len() < 6 {
        return ExtractOutcome::Unsupported;
    }

    if head[0] == b'P' && head[1] == b'K' {
        match extract_zip_meta(&mut file, &head, expected_size) {
            Some(bytes) => ExtractOutcome::Cached { bytes, reached_eof: true },
            None => ExtractOutcome::Unsupported,
        }
    } else if &head[..6] == b"EU4txt" {
        extract_plain_meta(&mut file, head, expected_size)
    } else {
        ExtractOutcome::Unsupported
    }
}

fn outcome_to_cache(scanned: ScannedFile, outcome: ExtractOutcome) -> Option<CachedMeta> {
    match outcome {
        ExtractOutcome::Cached { bytes, reached_eof } => Some(CachedMeta {
            file_size: scanned.size,
            ft_low: scanned.ft.dwLowDateTime,
            ft_high: scanned.ft.dwHighDateTime,
            bytes: Some(Arc::new(bytes)),
            reached_eof,
        }),
        ExtractOutcome::Unsupported => {
            Some(CachedMeta { file_size: scanned.size, ft_low: scanned.ft.dwLowDateTime, ft_high: scanned.ft.dwHighDateTime, bytes: None, reached_eof: true })
        }
        ExtractOutcome::IoError => None,
    }
}

struct PrefetchJob {
    key: String,
    path: PathBuf,
    scanned: ScannedFile,
}

struct MetaExtractWork {
    jobs: Vec<PrefetchJob>,
    next: AtomicUsize,
    abandoned: AtomicBool,
    results: Mutex<Vec<Option<(String, CachedMeta)>>>,
}

impl Work for MetaExtractWork {
    fn work(&self, _on_worker: bool) {
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let idx = self.next.fetch_add(1, Ordering::Relaxed);
            if idx >= self.jobs.len() {
                return;
            }
            let job = &self.jobs[idx];
            if let Some(cached) = outcome_to_cache(job.scanned, extract_meta_from_disk(&job.path, job.scanned.size)) {
                let mut guard = self.results.lock().unwrap_or_else(|e| e.into_inner());
                guard[idx] = Some((job.key.clone(), cached));
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

fn prefetch_meta_entries(jobs: Vec<PrefetchJob>) {
    if jobs.is_empty() {
        return;
    }
    let pool = crate::loading::pool();
    let extracted: Vec<(String, CachedMeta)> = if jobs.len() == 1 || pool.is_broken() {
        jobs.into_iter().filter_map(|job| outcome_to_cache(job.scanned, extract_meta_from_disk(&job.path, job.scanned.size)).map(|c| (job.key, c))).collect()
    } else {
        let count = jobs.len();
        let work = Arc::new(MetaExtractWork { jobs, next: AtomicUsize::new(0), abandoned: AtomicBool::new(false), results: Mutex::new(vec![None; count]) });
        if pool.run_draining(work.clone(), POOL_TIMEOUT, "save-list: metadata prefetch timed out").is_none() {
            return;
        }
        let mut guard = work.results.lock().unwrap_or_else(|e| e.into_inner());
        guard.drain(..).flatten().collect()
    };

    if extracted.is_empty() {
        return;
    }
    let mut cache = META_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert_batch(extracted);
}

#[called_by_game]
unsafe extern "C" fn sort_by_mtime(vec_ptr: usize, dummy: usize) {
    eu4_harmony_core_base::guarded("save list sort", || {
        if vec_ptr == 0 {
            return;
        }
        let begin = (vec_ptr as *const usize).read();
        let end = ((vec_ptr + 8) as *const usize).read();
        if begin == 0 || end <= begin || !(end - begin).is_multiple_of(game_string::OBJECT) {
            ORIGINAL_SORT.get()(vec_ptr, dummy);
            return;
        }
        let count = (end - begin) / game_string::OBJECT;
        if count == 0 {
            return;
        }

        // Inside an active save-list refresh (`IN_SAVE_LIST > 0`), reuse the
        // directory scan produced by `enum_subdirs` (or store a fresh one for
        // `try_load_cached_entry`). Outside that scope (e.g. the in-game Save
        // Game dialog `0x13b7b30`), keep the scan local to this call so it
        // never goes stale across saves.
        let in_save_list = IN_SAVE_LIST.with(Cell::get) > 0;
        let first_text = std::str::from_utf8(game_string::text(begin as *const u8)).ok();
        let scanned_parent = first_text.and_then(split_parent_and_name).map(|(p, _)| p.to_owned());

        let mut local_scan: Option<ScannedDir> = None;
        if in_save_list {
            let has_matching_scan =
                scanned_parent.as_deref().is_some_and(|parent| SCANNED_DIR.with(|slot| slot.borrow().as_ref().is_some_and(|s| s.virtual_dir == parent)));
            if !has_matching_scan {
                if let Some(parent) = scanned_parent.as_deref() {
                    if let Some(user_dir) = USER_DIR.get() {
                        if user_dir_owns_virtual_dir(user_dir, parent) {
                            if let Some(real_dir) = safe_relative_dir(user_dir, parent) {
                                if let Some(scanned) = scan_directory(parent, &real_dir) {
                                    SCANNED_DIR.with(|slot| *slot.borrow_mut() = Some(scanned));
                                }
                            }
                        }
                    }
                }
            }
        } else if let Some(parent) = scanned_parent.as_deref() {
            if let Some(user_dir) = USER_DIR.get() {
                if user_dir_owns_virtual_dir(user_dir, parent) {
                    if let Some(real_dir) = safe_relative_dir(user_dir, parent) {
                        local_scan = scan_directory(parent, &real_dir);
                    }
                }
            }
        }

        if count > 1 {
            let mut mtimes = Vec::with_capacity(count);
            for i in 0..count {
                let entry_ptr = (begin + i * game_string::OBJECT) as *const u8;
                let raw = game_string::text(entry_ptr);
                let lookup_ft = |scanned: &ScannedDir| -> Option<i64> {
                    let s = std::str::from_utf8(raw).ok()?;
                    let (parent, name) = split_parent_and_name(s)?;
                    if scanned.virtual_dir != parent {
                        return None;
                    }
                    let lower = name.to_lowercase();
                    let ft = scanned.files.get(&lower).map(|f| &f.ft).or_else(|| scanned.dir_mtimes.get(&lower))?;
                    Some(FILETIME_TO_MODTIME_FN.get()(ft))
                };
                let fast =
                    if in_save_list { SCANNED_DIR.with(|slot| slot.borrow().as_ref().and_then(lookup_ft)) } else { local_scan.as_ref().and_then(lookup_ft) };
                let mtime = match fast {
                    Some(t) => {
                        if speed::checked(&SPEED_UP) {
                            let native = physfs_mtime(raw);
                            speed::compared(&SPEED_UP, t == native, || {
                                format!("save-list-sort mtime mismatch for {:?}: fast={t} game={native}", String::from_utf8_lossy(raw))
                            });
                            native
                        } else {
                            t
                        }
                    }
                    None => physfs_mtime(raw),
                };
                mtimes.push(mtime);
            }

            let mut order: Vec<usize> = (0..count).collect();
            // Match `0x113e5b0`: strictly descending by `mtime`, stable on ties.
            order.sort_by(|&a, &b| mtimes[b].cmp(&mtimes[a]));

            let slots = std::slice::from_raw_parts_mut(begin as *mut [u8; game_string::OBJECT], count);
            let reordered: Vec<[u8; game_string::OBJECT]> = order.iter().map(|&idx| slots[idx]).collect();
            slots.copy_from_slice(&reordered);
        }

        if in_save_list && !speed::checked(&SPEED_UP) {
            let jobs: Vec<PrefetchJob> = SCANNED_DIR.with(|slot| {
                let guard = slot.borrow();
                let Some(scanned) = guard.as_ref() else {
                    return Vec::new();
                };
                let cache = META_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                let mut out = Vec::new();
                for i in 0..count {
                    let entry_ptr = (begin + i * game_string::OBJECT) as *const u8;
                    let Ok(s) = std::str::from_utf8(game_string::text(entry_ptr)) else {
                        continue;
                    };
                    let Some((parent, name)) = split_parent_and_name(s) else {
                        continue;
                    };
                    if parent != scanned.virtual_dir {
                        continue;
                    }
                    let Some(&meta_file) = scanned.files.get(&name.to_lowercase()) else {
                        continue;
                    };
                    let key = cache_key(parent, name);
                    if cache.get(&key).is_some_and(|c| c.matches(meta_file)) {
                        continue;
                    }
                    out.push(PrefetchJob { key, path: scanned.real_dir.join(name), scanned: meta_file });
                }
                out
            });
            prefetch_meta_entries(jobs);
        }
    });
}

#[repr(align(8))]
struct MemStream([u8; MemoryStream::SIZE]);

#[repr(C)]
struct SaveDesc {
    source: usize,
    streams: [usize; 4],
    zipped: u8,
    _pad: [u8; 7],
}

unsafe fn try_load_cached_entry(entry: usize, missing_dlcs: usize, missing_mods: usize, out_file_size: &mut u64) -> i32 {
    if entry == 0 || IN_SAVE_LIST.with(Cell::get) == 0 || speed::checked(&SPEED_UP) {
        return -1;
    }
    let Ok(virtual_path) = std::str::from_utf8(game_string::text((entry + ENTRY_PATH_OFFSET) as *const u8)) else {
        return -1;
    };
    let Some((parent, name)) = split_parent_and_name(virtual_path) else {
        return -1;
    };
    let scanned_file = SCANNED_DIR.with(|slot| {
        let guard = slot.borrow();
        let scanned = guard.as_ref()?;
        if scanned.virtual_dir != parent {
            return None;
        }
        scanned.files.get(&name.to_lowercase()).copied()
    });
    let Some(scanned_file) = scanned_file else {
        return -1;
    };

    let key = cache_key(parent, name);
    let (bytes, reached_eof, file_size) = {
        let cache = META_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cached) = cache.get(&key).filter(|c| c.matches(scanned_file)) else {
            return -1;
        };
        let Some(bytes) = cached.bytes.as_ref() else {
            return -1;
        };
        (Arc::clone(bytes), cached.reached_eof, cached.file_size)
    };

    if bytes.is_empty() {
        return -1;
    }

    // Zero both `std::vector<std::string>` outputs (24 bytes each), matching `0x11bfd17`.
    std::ptr::write_bytes(missing_dlcs as *mut u8, 0, 24);
    std::ptr::write_bytes(missing_mods as *mut u8, 0, 24);

    let m = eu4_harmony_core_native::hooked_memory();
    let mut mem_stream = MemStream([0u8; MemoryStream::SIZE]);
    if MemoryStream::MAKE.call(&m, [mem_stream.0.as_mut_ptr() as usize, bytes.as_ptr() as usize, bytes.len(), 0, 1, 0, 0, 0]).is_err() {
        return -1;
    }
    let mut desc = SaveDesc { source: mem_stream.0.as_mut_ptr() as usize, streams: [0; 4], zipped: 0, _pad: [0; 7] };

    let res = PARSE_META_AND_COMPAT_FN.get()(entry, &mut desc as *mut SaveDesc as usize, missing_dlcs, missing_mods);

    if !reached_eof {
        let pos = u32::from_le_bytes(mem_stream.0[MemoryStream::AT..MemoryStream::AT + 4].try_into().unwrap()) as usize;
        if res == 0 || pos + 16 >= bytes.len() {
            VEC_DESTROY_FN.get()(missing_dlcs);
            VEC_DESTROY_FN.get()(missing_mods);
            return -1;
        }
    }

    *out_file_size = file_size;
    i32::from(res != 0)
}

mid_hook! {
    /// Replaces `0x11bfbe8..0x11bfbfc` in `0x11bfbc0`: skips the redundant
    /// `SetFileAttributesA` call on virtual paths and tries to parse the
    /// entry's cached `meta` bytes directly. On hit, initializes the teardown
    /// slots expected after `0x11bfd6e` and resumes there with `rbx = res` and
    /// `r12 = file_size`; on miss, resumes at `0x11bfbfc`.
    LOAD_ENTRY_HOOK(ctx) -> Hit = LOAD_ENTRY_HIT, Fallback = LOAD_ENTRY_FALLBACK => {
        let rsp = ctx.rsp();
        let mut file_size = 0u64;
        let res = unsafe {
            try_load_cached_entry(
                ctx.r14,
                rsp + LOAD_ENTRY_MISSING_DLCS_RSP,
                rsp + LOAD_ENTRY_MISSING_MODS_RSP,
                &mut file_size,
            )
        };
        if res >= 0 {
            ctx.rbx = res as usize;
            ctx.r12 = file_size as usize;
            unsafe {
                ((rsp + LOAD_ENTRY_STREAM0_RSP) as *mut usize).write(0);
                ((rsp + LOAD_ENTRY_STREAM1_RSP) as *mut usize).write(0);
                ((rsp + LOAD_ENTRY_STREAM2_RSP) as *mut usize).write(0);
                ((rsp + LOAD_ENTRY_STREAM3_RSP) as *mut usize).write(0);
                ((rsp + LOAD_ENTRY_STREAM_NAME_RSP) as *mut usize).write(0);
                ((rsp + LOAD_ENTRY_STREAM_NAME_RSP + game_string::SIZE) as *mut usize).write(0);
                ((rsp + LOAD_ENTRY_STREAM_NAME_RSP + game_string::CAPACITY) as *mut usize).write(game_string::INLINE);
                ((rsp + LOAD_ENTRY_FILE_HOLDER_RSP) as *mut usize).write(0);
            }
            Exit::Hit
        } else {
            Exit::Fallback
        }
    }
}

mid_hook! {
    /// Replaces `0x1173a67..0x1173a7d` at the end of the local save loop in
    /// `0x1172e30`: destroys the file list vector at `[rbp + 0x20]`, flushes
    /// the deferred `CListBox` layout at `[rbp + 0x58]` once before scrollbar
    /// restore, sets `rcx = rbp + 0x88`, and resumes at `0x1173e0e`.
    IN_GAME_LOCAL_FLUSH_HOOK(ctx) -> Next = IN_GAME_FLUSH_NEXT => {
        unsafe {
            let vec_ptr = ctx.rbp + IN_GAME_VEC_OFFSET;
            let listbox = ((ctx.rbp + IN_GAME_LISTBOX_OFFSET) as *const usize).read();
            VEC_DESTROY_FN.get()(vec_ptr);
            flush_listbox(listbox);
        }
        ctx.rcx = ctx.rbp + IN_GAME_DIR_NAME_OFFSET;
        Exit::Next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_base::zip::{write as zip_write, Entry};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eu4h_save_list_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn split_and_relative_dir_rejects_traversal() {
        assert_eq!(split_parent_and_name("save games/test.eu4"), Some(("save games", "test.eu4")));
        assert_eq!(split_parent_and_name("save games/sub/a.eu4"), Some(("save games/sub", "a.eu4")));
        assert_eq!(split_parent_and_name("plain.eu4"), None);
        let root = Path::new(r"C:\Users\player\EU4");
        assert!(safe_relative_dir(root, "save games").is_some());
        assert!(safe_relative_dir(root, "save games/../secret").is_none());
        assert!(safe_relative_dir(root, "C:/Windows").is_none());
    }

    #[test]
    fn stable_descending_order_preserves_ties() {
        let mtimes = [100i64, 300, 200, 300, 100];
        let mut order: Vec<usize> = (0..mtimes.len()).collect();
        order.sort_by(|&a, &b| mtimes[b].cmp(&mtimes[a]));
        assert_eq!(order, vec![1, 3, 2, 0, 4]);
    }

    #[test]
    fn extract_meta_handles_zip_plain_and_corrupt_saves() {
        let dir = temp_dir("extract");

        // 1. Compressed ZIP save with deflated `meta` and large `gamestate`.
        let meta = b"EU4txt\ndate=1800.7.1\nplayer=\"FRA\"\nsavegame_version={first=1 second=37}\n";
        let packed_meta = miniz_oxide::deflate::compress_to_vec(meta, 6);
        let meta_entry = Entry { method: DEFLATED, packed: packed_meta.len(), ..Entry::stored(b"meta", meta) };
        let body = vec![b'A'; 32 * 1024];
        let body_entry = Entry::stored(b"gamestate", &body);
        let zip_bytes = zip_write([(&meta_entry, packed_meta.as_slice()), (&body_entry, body.as_slice())]);
        let zip_path = dir.join("compressed.eu4");
        std::fs::write(&zip_path, &zip_bytes).unwrap();
        match extract_meta_from_disk(&zip_path, zip_bytes.len() as u64) {
            ExtractOutcome::Cached { bytes, reached_eof } => {
                assert_eq!(bytes, meta);
                assert!(reached_eof);
            }
            _ => panic!("expected cached ZIP meta"),
        }

        // 2. Large plain-text save truncates cleanly after `start_date=` with >=64 trailing bytes.
        let mut plain = b"EU4txt\ndate=1800.7.1\nplayer=\"TUR\"\nrevolution={\n\tdate=1750.1.1\n}\nstart_date=1444.11.11\n".to_vec();
        plain.extend_from_slice(&vec![b'x'; 200_000]);
        let plain_path = dir.join("plain.eu4");
        std::fs::write(&plain_path, &plain).unwrap();
        let (got_plain, eof_plain) = match extract_meta_from_disk(&plain_path, plain.len() as u64) {
            ExtractOutcome::Cached { bytes, reached_eof } => (bytes, reached_eof),
            _ => panic!("expected cached plain save prefix"),
        };
        assert!(!eof_plain);
        assert!(got_plain.len() < 1024);
        assert!(got_plain.windows(b"start_date=1444.11.11".len()).any(|w| w == b"start_date=1444.11.11"));

        // 3. Corrupt `meta` payload/CRC falls back (`Unsupported`).
        let mut corrupt = zip_bytes.clone();
        corrupt[34] ^= 0xff;
        let corrupt_path = dir.join("corrupt.eu4");
        std::fs::write(&corrupt_path, &corrupt).unwrap();
        assert!(matches!(extract_meta_from_disk(&corrupt_path, corrupt.len() as u64), ExtractOutcome::Unsupported));

        // 4. Uncompressed binary save falls back (`Unsupported`).
        let bin_path = dir.join("binary.eu4");
        std::fs::write(&bin_path, b"EU4bin\x01\x02\x03\x04").unwrap();
        assert!(matches!(extract_meta_from_disk(&bin_path, 10), ExtractOutcome::Unsupported));

        // 5. Missing file returns transient `IoError` (not cached negatively).
        let missing = dir.join("does_not_exist.eu4");
        assert!(matches!(extract_meta_from_disk(&missing, 100), ExtractOutcome::IoError));
        assert!(outcome_to_cache(ScannedFile { ft: FILETIME { dwLowDateTime: 1, dwHighDateTime: 2 }, size: 100 }, ExtractOutcome::IoError).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_cache_evicts_when_byte_cap_exceeded() {
        let mut cache = MetaCache::default();
        let big = CachedMeta { file_size: 20_000_000, ft_low: 1, ft_high: 2, bytes: Some(Arc::new(vec![0u8; 20 * 1024 * 1024])), reached_eof: false };
        cache.insert_batch(vec![("save games/a.eu4".into(), big.clone())]);
        assert!(cache.get("save games/a.eu4").is_some());
        assert_eq!(cache.total_bytes, 20 * 1024 * 1024);

        cache.insert_batch(vec![("save games/b.eu4".into(), big)]);
        assert!(cache.get("save games/a.eu4").is_none());
        assert!(cache.get("save games/b.eu4").is_some());
        assert_eq!(cache.total_bytes, 20 * 1024 * 1024);
    }

    #[test]
    fn scan_directory_sorts_ascii_subdirs_and_flags_non_ascii() {
        let dir = temp_dir("scan");
        std::fs::create_dir(dir.join("zebra")).unwrap();
        std::fs::create_dir(dir.join("alpha")).unwrap();
        std::fs::write(dir.join("MySave.eu4"), b"EU4txt\n").unwrap();

        let scanned = scan_directory("save games", &dir).unwrap();
        assert_eq!(scanned.subdirs, vec!["alpha", "zebra"]);
        assert!(!scanned.has_non_ascii_subdir);
        assert!(!scanned.has_reparse_subdir);
        assert_eq!(scanned.files.get("mysave.eu4").map(|f| f.size), Some(7));

        std::fs::create_dir(dir.join("中文目录")).unwrap();
        let scanned2 = scan_directory("save games", &dir).unwrap();
        assert!(scanned2.has_non_ascii_subdir);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_meta_invalidates_on_size_or_mtime_change() {
        let ft1 = FILETIME { dwLowDateTime: 100, dwHighDateTime: 200 };
        let ft2 = FILETIME { dwLowDateTime: 101, dwHighDateTime: 200 };
        let cached = CachedMeta { file_size: 4096, ft_low: 100, ft_high: 200, bytes: Some(Arc::new(b"EU4txt\n".to_vec())), reached_eof: true };
        assert!(cached.matches(ScannedFile { ft: ft1, size: 4096 }));
        assert!(!cached.matches(ScannedFile { ft: ft2, size: 4096 }));
        assert!(!cached.matches(ScannedFile { ft: ft1, size: 4097 }));
    }
}

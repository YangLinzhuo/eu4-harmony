//! Pure-Rust typed forwarding wrappers for every `System32\version.dll` export.
//!
//! Each wrapper uses standard LLVM codegen with full `.pdata` unwind entries
//! instead of hand-written `global_asm!` trampolines, and is exported directly
//! under its Win32 name and exact ordinal by `build.rs` (`/EXPORT:<Name>,@<ord>`).
use crate::resolve;
use std::ffi::c_void;

macro_rules! forward_export {
    ($index:expr, $name:ident, ($($arg:ident : $ty:ty),*) -> $ret:ty) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "system" fn $name($($arg: $ty),*) -> $ret {
            let addr = resolve($index);
            if addr == 0 {
                return 0;
            }
            let target: unsafe extern "system" fn($($ty),*) -> $ret = std::mem::transmute(addr);
            target($($arg),*)
        }
    };
}

forward_export!(0, GetFileVersionInfoA, (filename: *const u8, handle: u32, len: u32, data: *mut c_void) -> i32);
forward_export!(1, GetFileVersionInfoByHandle, (flags: usize, file: usize, data: usize, len: usize) -> usize);
forward_export!(2, GetFileVersionInfoExA, (flags: u32, filename: *const u8, handle: u32, len: u32, data: *mut c_void) -> i32);
forward_export!(3, GetFileVersionInfoExW, (flags: u32, filename: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32);
forward_export!(4, GetFileVersionInfoSizeA, (filename: *const u8, handle: *mut u32) -> u32);
forward_export!(5, GetFileVersionInfoSizeExA, (flags: u32, filename: *const u8, handle: *mut u32) -> u32);
forward_export!(6, GetFileVersionInfoSizeExW, (flags: u32, filename: *const u16, handle: *mut u32) -> u32);
forward_export!(7, GetFileVersionInfoSizeW, (filename: *const u16, handle: *mut u32) -> u32);
forward_export!(8, GetFileVersionInfoW, (filename: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32);
forward_export!(
    9,
    VerFindFileA,
    (flags: u32, file: *const u8, win_dir: *const u8, app_dir: *const u8, cur_dir: *mut u8, cur_len: *mut u32, dest_dir: *mut u8, dest_len: *mut u32) -> u32
);
forward_export!(
    10,
    VerFindFileW,
    (flags: u32, file: *const u16, win_dir: *const u16, app_dir: *const u16, cur_dir: *mut u16, cur_len: *mut u32, dest_dir: *mut u16, dest_len: *mut u32) -> u32
);
forward_export!(
    11,
    VerInstallFileA,
    (flags: u32, src_file: *const u8, dest_file: *const u8, src_dir: *const u8, dest_dir: *const u8, cur_dir: *const u8, tmp_file: *mut u8, tmp_len: *mut u32) -> u32
);
forward_export!(
    12,
    VerInstallFileW,
    (flags: u32, src_file: *const u16, dest_file: *const u16, src_dir: *const u16, dest_dir: *const u16, cur_dir: *const u16, tmp_file: *mut u16, tmp_len: *mut u32) -> u32
);
forward_export!(13, VerLanguageNameA, (lang: u32, out: *mut u8, size: u32) -> u32);
forward_export!(14, VerLanguageNameW, (lang: u32, out: *mut u16, size: u32) -> u32);
forward_export!(15, VerQueryValueA, (block: *const c_void, sub_block: *const u8, buf: *mut *const c_void, len: *mut u32) -> i32);
forward_export!(16, VerQueryValueW, (block: *const c_void, sub_block: *const u16, buf: *mut *const c_void, len: *mut u32) -> i32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_wrapper_count_and_names_match_export_table() {
        assert_eq!(
            crate::EXPORT_NAMES,
            [
                "GetFileVersionInfoA",
                "GetFileVersionInfoByHandle",
                "GetFileVersionInfoExA",
                "GetFileVersionInfoExW",
                "GetFileVersionInfoSizeA",
                "GetFileVersionInfoSizeExA",
                "GetFileVersionInfoSizeExW",
                "GetFileVersionInfoSizeW",
                "GetFileVersionInfoW",
                "VerFindFileA",
                "VerFindFileW",
                "VerInstallFileA",
                "VerInstallFileW",
                "VerLanguageNameA",
                "VerLanguageNameW",
                "VerQueryValueA",
                "VerQueryValueW",
            ]
        );
    }

    #[test]
    fn typed_wrappers_forward_live_version_calls() {
        let mut buf = [0u16; 128];
        let written = unsafe { VerLanguageNameW(0x0409, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        assert!(written > 0 && written < buf.len());
        let name = String::from_utf16_lossy(&buf[..written]);
        assert!(name.contains("English") || name.contains("英语"), "unexpected language name {name:?}");
    }
}

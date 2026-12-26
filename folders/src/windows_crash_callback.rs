//! Cleans up legacy per-user Windows Error Reporting
//! `RuntimeExceptionHelperModules` entries left by earlier Harmony builds.
//!
//! Harmony no longer registers an out-of-process WER callback DLL; fail-fast
//! crash minidumps are captured via Windows's built-in `LocalDumps` rule
//! (configured optionally from Harmony Settings -> Advanced).
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::{
        RegCloseKey, RegDeleteKeyValueW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
    },
};

const KEY: PCWSTR = w!(r"Software\Microsoft\Windows\Windows Error Reporting\RuntimeExceptionHelperModules");
const LEGACY_ENTRIES: [&str; 2] = ["eu4_harmony_crash_dumps.dll", "eu4_harmony_core.dll"];

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn is_harmony_legacy_entry(value_name: &str) -> bool {
    let file = value_name.rsplit(['\\', '/']).next().unwrap_or(value_name);
    LEGACY_ENTRIES.iter().any(|entry| file.eq_ignore_ascii_case(entry))
}

fn delete_entry(dll: &Path) -> crate::Result<()> {
    let path: Vec<_> = dll.as_os_str().encode_wide().chain([0]).collect();
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, path.as_ptr()) };
    match status {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        _ => Err(std::io::Error::from_raw_os_error(status as i32).to_string()),
    }
}

/// Remove any legacy callback entries for this installation from the current account.
pub fn forget(folder: &Path) -> crate::Result<()> {
    let abs = std::path::absolute(folder).map_err(|e| e.to_string())?;
    for name in LEGACY_ENTRIES {
        delete_entry(&abs.join(name))?;
    }
    Ok(())
}

/// Remove every legacy Harmony entry under the current account's
/// `RuntimeExceptionHelperModules` key (across Workshop, Beta, manual installs,
/// and moved libraries), leaving all other applications' entries untouched.
pub fn forget_all_legacy() -> crate::Result<usize> {
    let mut handle: HKEY = null_mut();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, KEY, 0, KEY_QUERY_VALUE | KEY_SET_VALUE, &mut handle) };
    match status {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(0),
        _ => return Err(std::io::Error::from_raw_os_error(status as i32).to_string()),
    }
    let key = RegKey(handle);

    let mut to_remove: Vec<Vec<u16>> = Vec::new();
    let mut buf = vec![0u16; 512];
    let mut index = 0u32;
    loop {
        let mut len = buf.len() as u32;
        let status = unsafe { RegEnumValueW(key.0, index, buf.as_mut_ptr(), &mut len, null_mut(), null_mut(), null_mut(), null_mut()) };
        match status {
            ERROR_SUCCESS => {
                let slice = &buf[..len as usize];
                let name = String::from_utf16_lossy(slice);
                if is_harmony_legacy_entry(&name) {
                    let mut wide = Vec::with_capacity(slice.len() + 1);
                    wide.extend_from_slice(slice);
                    wide.push(0);
                    to_remove.push(wide);
                }
                index += 1;
            }
            ERROR_MORE_DATA => {
                let next_len = (buf.len() * 2).min(32768);
                if next_len == buf.len() {
                    index += 1;
                    continue;
                }
                buf.resize(next_len, 0);
            }
            ERROR_NO_MORE_ITEMS => break,
            _ => return Err(std::io::Error::from_raw_os_error(status as i32).to_string()),
        }
    }

    let mut removed = 0usize;
    for wide in to_remove {
        let status = unsafe { RegDeleteValueW(key.0, wide.as_ptr()) };
        match status {
            ERROR_SUCCESS => removed += 1,
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {}
            _ => return Err(std::io::Error::from_raw_os_error(status as i32).to_string()),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::is_harmony_legacy_entry;

    #[test]
    fn matches_only_harmony_wer_helper_dll_names() {
        assert!(is_harmony_legacy_entry(r"C:\Program Files (x86)\Steam\steamapps\workshop\content\236850\3850559443\eu4-harmony\eu4_harmony_crash_dumps.dll"));
        assert!(is_harmony_legacy_entry(r"D:\Games\EU4\eu4-harmony\EU4_HARMONY_CRASH_DUMPS.DLL"));
        assert!(is_harmony_legacy_entry(r"D:\Games\EU4\eu4-harmony\eu4_harmony_core.dll"));
        assert!(!is_harmony_legacy_entry(r"C:\Program Files\OtherApp\wer_helper.dll"));
        assert!(!is_harmony_legacy_entry(r"C:\Windows\System32\faultrep.dll"));
    }
}

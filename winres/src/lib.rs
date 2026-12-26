//! Generates standard 32-bit Windows `.res` files carrying one `RT_VERSION`
//! (`VS_VERSION_INFO`) resource with no external crates or `rc.exe` lookup.
//!
//! Every shipped binary (`version.dll`, `eu4_harmony_core.dll`,
//! `eu4-harmony.exe`) links this resource from
//! its `build.rs` so Windows Explorer, external tools, and security scanners
//! see consistent product metadata.
use std::{env, fs, path::PathBuf};

/// `VS_FIXEDFILEINFO.dwFileType` value embedded in the version resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    /// Executable application (`VFT_APP = 0x0000_0001`).
    App,
    /// Dynamic-link library (`VFT_DLL = 0x0000_0002`).
    Dll,
}

impl FileType {
    const fn raw(self) -> u32 {
        match self {
            Self::App => 0x0000_0001,
            Self::Dll => 0x0000_0002,
        }
    }
}

/// Metadata written into `VS_FIXEDFILEINFO` and `StringFileInfo\040904B0`.
#[derive(Clone, Copy, Debug)]
pub struct VersionInfo<'a> {
    pub version: &'a str,
    pub company_name: &'a str,
    pub file_description: &'a str,
    pub internal_name: &'a str,
    pub legal_copyright: &'a str,
    pub original_filename: &'a str,
    pub product_name: &'a str,
    pub extra_strings: &'a [(&'a str, &'a str)],
}

impl<'a> VersionInfo<'a> {
    /// Standard Harmony metadata for a shipped binary with the given
    /// description and filename.
    pub const fn harmony(version: &'a str, file_description: &'a str, filename: &'a str) -> Self {
        Self {
            version,
            company_name: "Kisin Wen",
            file_description,
            internal_name: filename,
            legal_copyright: "Copyright (c) 2026 Kisin Wen (MIT License)",
            original_filename: filename,
            product_name: "Harmony",
            extra_strings: &[],
        }
    }

    /// Attaches additional `StringFileInfo\040904B0` entries (such as
    /// `ProxyRevision` on `version.dll`).
    pub const fn with_extra_strings(mut self, extra_strings: &'a [(&'a str, &'a str)]) -> Self {
        self.extra_strings = extra_strings;
        self
    }
}

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16() {
        push_u16(buf, unit);
    }
    push_u16(buf, 0);
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// Aligns `buf` to a 4-byte boundary, writes a Win32 version-resource node
/// header (`wLength`, `wValueLength`, `wType`, `szKey`, 4-byte padding), runs
/// `body`, and patches `wLength` (excluding any inter-sibling padding before
/// the next node, matching `rc.exe` and `VerQueryValueW`).
fn version_node(buf: &mut Vec<u8>, key: &str, value_length: u16, node_type: u16, body: impl FnOnce(&mut Vec<u8>)) {
    pad4(buf);
    let start = buf.len();
    push_u16(buf, 0);
    push_u16(buf, value_length);
    push_u16(buf, node_type);
    push_utf16_nul(buf, key);
    pad4(buf);
    body(buf);
    let len = u16::try_from(buf.len() - start).expect("version resource node fits in u16");
    buf[start..start + 2].copy_from_slice(&len.to_le_bytes());
}

fn parse_version(version: &str) -> (u16, u16, u16) {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// Builds a 32-bit Windows `.res` binary containing one `RT_VERSION`
/// (`VS_VERSION_INFO`) resource.
pub fn build_version_res(meta: &VersionInfo<'_>, file_type: FileType) -> Vec<u8> {
    let (major, minor, patch) = parse_version(meta.version);
    let ver_ms = (u32::from(major) << 16) | u32::from(minor);
    let ver_ls = u32::from(patch) << 16;

    let mut info = Vec::new();
    // VS_VERSIONINFO (wValueLength = 52 bytes for VS_FIXEDFILEINFO, wType = 0 binary).
    version_node(&mut info, "VS_VERSION_INFO", 52, 0, |buf| {
        push_u32(buf, 0xFEEF_04BD); // dwSignature
        push_u32(buf, 0x0001_0000); // dwStrucVersion
        push_u32(buf, ver_ms); // dwFileVersionMS
        push_u32(buf, ver_ls); // dwFileVersionLS
        push_u32(buf, ver_ms); // dwProductVersionMS
        push_u32(buf, ver_ls); // dwProductVersionLS
        push_u32(buf, 0x0000_003F); // dwFileFlagsMask (VS_FFI_FILEFLAGSMASK)
        push_u32(buf, 0); // dwFileFlags
        push_u32(buf, 0x0004_0004); // dwFileOS (VOS_NT_WINDOWS32)
        push_u32(buf, file_type.raw()); // dwFileType
        push_u32(buf, 0); // dwFileSubtype
        push_u32(buf, 0); // dwFileDateMS
        push_u32(buf, 0); // dwFileDateLS

        let strings = [
            ("CompanyName", meta.company_name),
            ("FileDescription", meta.file_description),
            ("FileVersion", meta.version),
            ("InternalName", meta.internal_name),
            ("LegalCopyright", meta.legal_copyright),
            ("OriginalFilename", meta.original_filename),
            ("ProductName", meta.product_name),
            ("ProductVersion", meta.version),
        ];

        version_node(buf, "StringFileInfo", 0, 1, |buf| {
            // English (US) 0x0409 + Unicode 0x04B0.
            version_node(buf, "040904B0", 0, 1, |buf| {
                for &(key, value) in strings.iter().chain(meta.extra_strings.iter()) {
                    let units = u16::try_from(value.encode_utf16().count() + 1).expect("string length fits in u16");
                    version_node(buf, key, units, 1, |buf| {
                        push_utf16_nul(buf, value);
                    });
                }
            });
        });

        version_node(buf, "VarFileInfo", 0, 1, |buf| {
            version_node(buf, "Translation", 4, 0, |buf| {
                push_u16(buf, 0x0409); // en-US
                push_u16(buf, 0x04B0); // Unicode (1200)
            });
        });
    });

    let mut res = Vec::with_capacity(64 + info.len() + 4);
    // 32-byte empty header marking a 32-bit Windows .res file.
    push_u32(&mut res, 0); // DataSize
    push_u32(&mut res, 32); // HeaderSize
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 0); // TYPE = 0
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 0); // NAME = 0
    push_u32(&mut res, 0); // DataVersion
    push_u16(&mut res, 0); // MemoryFlags
    push_u16(&mut res, 0); // LanguageId
    push_u32(&mut res, 0); // Version
    push_u32(&mut res, 0); // Characteristics

    // RT_VERSION (16), ID 1 (VS_VERSION_INFO).
    push_u32(&mut res, u32::try_from(info.len()).expect("version info fits in u32"));
    push_u32(&mut res, 32); // HeaderSize
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 16); // RT_VERSION
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 1); // VS_VERSION_INFO
    push_u32(&mut res, 0); // DataVersion
    push_u16(&mut res, 0x0030); // MOVEABLE | PURE
    push_u16(&mut res, 0x0409); // en-US
    push_u32(&mut res, 0); // Version
    push_u32(&mut res, 0); // Characteristics
    res.extend_from_slice(&info);
    pad4(&mut res);
    res
}

fn write_res(meta: &VersionInfo<'_>, file_type: FileType) -> PathBuf {
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out.join("version_info.res");
    fs::write(&res_path, build_version_res(meta, file_type)).expect("write version_info.res");
    res_path
}

/// Writes `OUT_DIR/version_info.res` and links it into the crate's `cdylib`,
/// and strips the build-machine directory from the PE RSDS PDB path.
pub fn emit_cdylib(meta: &VersionInfo<'_>) {
    assert_eq!(env::var("CARGO_CFG_TARGET_OS").unwrap(), "windows");
    let res_path = write_res(meta, FileType::Dll);
    let path = res_path.to_str().expect("OUT_DIR must be valid UTF-8");
    println!("cargo:rustc-cdylib-link-arg={path}");
    println!("cargo:rustc-cdylib-link-arg=/PDBALTPATH:%_PDB%");
}

/// Writes `OUT_DIR/version_info.res` and links it into the named `bin` target,
/// and strips the build-machine directory from the PE RSDS PDB path.
pub fn emit_bin(bin_name: &str, meta: &VersionInfo<'_>) {
    assert_eq!(env::var("CARGO_CFG_TARGET_OS").unwrap(), "windows");
    let res_path = write_res(meta, FileType::App);
    let path = res_path.to_str().expect("OUT_DIR must be valid UTF-8");
    println!("cargo:rustc-link-arg-bin={bin_name}={path}");
    println!("cargo:rustc-link-arg-bin={bin_name}=/PDBALTPATH:%_PDB%");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    #[link(name = "version")]
    extern "system" {
        fn VerQueryValueW(block: *const c_void, sub_block: *const u16, buffer: *mut *const c_void, len: *mut u32) -> i32;
    }

    fn verify_resource(meta: &VersionInfo<'_>, file_type: FileType) {
        let res = build_version_res(meta, file_type);
        let data_size = u32::from_le_bytes(res[32..36].try_into().unwrap()) as usize;
        let raw_block = &res[64..64 + data_size];
        let mut aligned = vec![0u32; data_size.div_ceil(4)];
        unsafe {
            std::ptr::copy_nonoverlapping(raw_block.as_ptr(), aligned.as_mut_ptr().cast::<u8>(), data_size);
        }

        let query_raw = |sub_block: &str| -> (*const c_void, usize) {
            let sub_w: Vec<u16> = sub_block.encode_utf16().chain([0]).collect();
            let mut ptr: *const c_void = std::ptr::null();
            let mut len: u32 = 0;
            let ok = unsafe { VerQueryValueW(aligned.as_ptr().cast(), sub_w.as_ptr(), &mut ptr, &mut len) };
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

        let (major, minor, patch) = parse_version(meta.version);
        let expected_ms = (u32::from(major) << 16) | u32::from(minor);
        let expected_ls = u32::from(patch) << 16;

        let (fixed_ptr, fixed_len) = query_raw(r"\");
        assert_eq!(fixed_len, 52);
        assert!(fixed_ptr.cast::<u32>().is_aligned());
        let fixed = unsafe { std::slice::from_raw_parts(fixed_ptr.cast::<u32>(), 13) };
        assert_eq!(fixed[0], 0xFEEF_04BD);
        assert_eq!(fixed[2], expected_ms);
        assert_eq!(fixed[3], expected_ls);
        assert_eq!(fixed[4], expected_ms);
        assert_eq!(fixed[5], expected_ls);
        assert_eq!(fixed[9], file_type.raw());

        assert_eq!(read_string(r"\StringFileInfo\040904B0\CompanyName"), meta.company_name);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\FileDescription"), meta.file_description);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\FileVersion"), meta.version);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\InternalName"), meta.internal_name);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\LegalCopyright"), meta.legal_copyright);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\OriginalFilename"), meta.original_filename);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\ProductName"), meta.product_name);
        assert_eq!(read_string(r"\StringFileInfo\040904B0\ProductVersion"), meta.version);
        for &(key, value) in meta.extra_strings {
            assert_eq!(read_string(&format!(r"\StringFileInfo\040904B0\{key}")), value);
        }

        let (tr_ptr, tr_len) = query_raw(r"\VarFileInfo\Translation");
        assert_eq!(tr_len, 4);
        let tr = unsafe { std::slice::from_raw_parts(tr_ptr.cast::<u16>(), 2) };
        assert_eq!(tr, &[0x0409, 0x04B0]);
    }

    #[test]
    fn dll_and_app_resources_parse_through_ver_query_value() {
        let dll = VersionInfo::harmony("1.4.2", "Harmony Core for Europa Universalis IV", "eu4_harmony_core.dll");
        verify_resource(&dll, FileType::Dll);

        let proxy = VersionInfo::harmony("2.0.0", "Harmony for Europa Universalis IV", "version.dll").with_extra_strings(&[("ProxyRevision", "2")]);
        verify_resource(&proxy, FileType::Dll);

        let app = VersionInfo::harmony("2.10.3-rc.1+abc", "Harmony CLI for Europa Universalis IV", "eu4-harmony.exe");
        verify_resource(&app, FileType::App);
    }

    #[test]
    fn parse_version_handles_suffixes_and_short_inputs() {
        assert_eq!(parse_version("1.4.0"), (1, 4, 0));
        assert_eq!(parse_version("1.4.0-beta.1+build.9"), (1, 4, 0));
        assert_eq!(parse_version("3.2"), (3, 2, 0));
        assert_eq!(parse_version("70000.1.2"), (0, 1, 2));
    }
}

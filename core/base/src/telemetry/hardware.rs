//! One-time hardware and OS inventory collected on a background thread at
//! startup, plus the active Direct3D 9 adapter recorded once the game creates
//! its rendering device.
//!
//! Deliberately excludes hostnames, usernames, MAC addresses, volume serials,
//! and filesystem paths so hardware reports remain privacy-safe in
//! troubleshooting archives.
use super::gpu::{AdapterLuid, GpuAdapterInfo};
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;
use windows_sys::core::{s, w, PCWSTR};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};
use windows_sys::Win32::System::SystemInformation::{
    CacheData, CacheUnified, GetLogicalProcessorInformationEx, GetNativeSystemInfo, GlobalMemoryStatusEx, RelationCache, RelationProcessorCore, MEMORYSTATUSEX,
    PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_ARCHITECTURE_ARM64, PROCESSOR_ARCHITECTURE_INTEL, SYSTEM_INFO, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};

/// Operating system summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsInfo {
    pub product: String,
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub ubr: Option<u32>,
    pub display_version: Option<String>,
    pub arch: &'static str,
    pub wine_version: Option<String>,
}

/// Core split reported on hybrid CPUs where Windows exposes distinct
/// `EfficiencyClass` values across physical cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HybridCores {
    pub performance: u32,
    pub efficiency: u32,
}

/// CPU topology, brand, cache and base clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuInfo {
    pub brand: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub hybrid_cores: Option<HybridCores>,
    pub l3_cache_bytes: Option<u64>,
    pub base_mhz: Option<u32>,
}

/// System physical memory and commit limit at startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryInfo {
    pub total_phys_bytes: u64,
    pub avail_phys_bytes: u64,
    pub total_pagefile_bytes: u64,
}

/// Swap-chain backbuffer dimensions in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackbufferSize {
    pub width: u32,
    pub height: u32,
}

/// The Direct3D 9 display adapter and presentation mode the game actually
/// created its rendering device on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct D3d9AdapterInfo {
    pub adapter_ordinal: u32,
    pub description: String,
    pub driver: String,
    pub driver_version: [u16; 4],
    pub vendor_id: u32,
    pub device_id: u32,
    pub luid: Option<AdapterLuid>,
    pub backbuffer: Option<BackbufferSize>,
    pub windowed: Option<bool>,
    pub refresh_hz: u32,
    pub vsync: Option<bool>,
}

impl D3d9AdapterInfo {
    pub fn format_line(&self) -> String {
        let [a, b, c, d] = self.driver_version;
        let driver = if self.driver.is_empty() { format!("driver {a}.{b}.{c}.{d}") } else { format!("driver {} {a}.{b}.{c}.{d}", self.driver) };
        let mut extras = Vec::new();
        if let Some(bb) = self.backbuffer {
            let mode = match self.windowed {
                Some(true) => "windowed",
                Some(false) => "fullscreen",
                None => "mode=?",
            };
            extras.push(format!("{}x{} {mode}", bb.width, bb.height));
        }
        if self.refresh_hz > 0 {
            extras.push(format!("{}Hz", self.refresh_hz));
        }
        if let Some(vsync) = self.vsync {
            extras.push(format!("vsync={}", if vsync { "on" } else { "off" }));
        }
        let suffix = if extras.is_empty() { String::new() } else { format!("; {}", extras.join(", ")) };
        format!("{} (adapter {}, {:04x}:{:04x}, {driver}){suffix}", self.description, self.adapter_ordinal, self.vendor_id, self.device_id)
    }
}

/// Complete hardware inventory for logs and `report.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareSnapshot {
    pub os: OsInfo,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub gpus: Vec<GpuAdapterInfo>,
    pub d3d9: Option<D3d9AdapterInfo>,
}

impl HardwareSnapshot {
    /// Collects static OS, CPU, RAM and DXGI GPU information.
    pub fn collect() -> Self {
        Self { os: collect_os(), cpu: collect_cpu(), memory: collect_memory(), gpus: super::gpu::enumerate_adapters(), d3d9: None }
    }

    /// Concise single-line summary for `core.log`.
    pub fn log_summary(&self) -> String {
        let os = format_os(&self.os);
        let cpu = format_cpu(&self.cpu);
        let ram = format_ram_short(&self.memory);
        let gpu = self.gpus.iter().filter(|g| !g.software).map(format_gpu_short).collect::<Vec<_>>().join(", ");
        let gpu = if gpu.is_empty() { self.gpus.first().map_or_else(|| "none detected".to_string(), format_gpu_short) } else { gpu };
        format!("os={os}; cpu={cpu}; ram={ram}; gpu={gpu}")
    }

    /// Structured multi-line section for `report.txt`.
    pub fn report_lines(&self) -> Vec<String> {
        let mut lines =
            vec![format!("OS: {}", format_os(&self.os)), format!("CPU: {}", format_cpu(&self.cpu)), format!("Memory: {}", format_ram_detail(&self.memory))];
        if self.gpus.is_empty() {
            lines.push("GPU: none detected via DXGI".into());
        } else {
            for (idx, gpu) in self.gpus.iter().enumerate() {
                let tag = if gpu.software { " [software]" } else { "" };
                lines.push(format!(
                    "GPU {idx}: {} ({:04x}:{:04x}, {} dedicated VRAM, {} shared){tag}",
                    gpu.description,
                    gpu.vendor_id,
                    gpu.device_id,
                    format_gib_mib(gpu.dedicated_vram_bytes),
                    format_gib_mib(gpu.shared_mem_bytes),
                ));
            }
        }
        if let Some(d3d9) = &self.d3d9 {
            lines.push(format!("Active D3D9 GPU: {}", d3d9.format_line()));
        }
        lines
    }
}

pub fn format_gib_mib(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", bytes as f64 / GIB)
    } else {
        format!("{:.0} MiB", bytes as f64 / MIB)
    }
}

fn format_cache_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MiB", bytes / (1024 * 1024))
    } else {
        format!("{} KiB", bytes / 1024)
    }
}

fn format_os(os: &OsInfo) -> String {
    let build = match os.ubr {
        Some(ubr) => format!("{}.{}.{}.{}", os.major, os.minor, os.build, ubr),
        None => format!("{}.{}.{}", os.major, os.minor, os.build),
    };
    let mut parts = vec![os.product.clone()];
    if let Some(dv) = &os.display_version {
        parts.push(dv.clone());
    }
    let mut out = format!("{} (build {build}, {})", parts.join(" "), os.arch);
    if let Some(wine) = &os.wine_version {
        out.push_str(&format!(" [Wine/Proton {wine}]"));
    }
    out
}

fn format_cpu(cpu: &CpuInfo) -> String {
    let mut detail = vec![format!("{}C/{}T", cpu.physical_cores, cpu.logical_cores)];
    if let Some(hybrid) = cpu.hybrid_cores {
        detail.push(format!("{}P+{}E", hybrid.performance, hybrid.efficiency));
    }
    if let Some(l3) = cpu.l3_cache_bytes {
        detail.push(format!("L3 {}", format_cache_bytes(l3)));
    }
    if let Some(mhz) = cpu.base_mhz {
        detail.push(format!("{mhz} MHz base"));
    }
    format!("{} ({})", cpu.brand, detail.join(", "))
}

fn format_ram_short(mem: &MemoryInfo) -> String {
    format!("{} total ({} avail)", format_gib_mib(mem.total_phys_bytes), format_gib_mib(mem.avail_phys_bytes))
}

fn format_ram_detail(mem: &MemoryInfo) -> String {
    format!(
        "{} total ({} available at startup, {} commit limit)",
        format_gib_mib(mem.total_phys_bytes),
        format_gib_mib(mem.avail_phys_bytes),
        format_gib_mib(mem.total_pagefile_bytes)
    )
}

fn format_gpu_short(gpu: &GpuAdapterInfo) -> String {
    let tag = if gpu.software { " [software]" } else { "" };
    format!("{} ({} VRAM){tag}", gpu.description, format_gib_mib(gpu.dedicated_vram_bytes))
}

// --- OS collection ---

#[repr(C)]
struct RtlOsVersionInfoExW {
    os_version_info_size: u32,
    major_version: u32,
    minor_version: u32,
    build_number: u32,
    platform_id: u32,
    csd_version: [u16; 128],
    service_pack_major: u16,
    service_pack_minor: u16,
    suite_mask: u16,
    product_type: u8,
    reserved: u8,
}

fn rtl_get_version() -> Option<(u32, u32, u32)> {
    let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) };
    if ntdll.is_null() {
        return None;
    }
    let proc = unsafe { GetProcAddress(ntdll, s!("RtlGetVersion")) }?;
    let func: unsafe extern "system" fn(*mut RtlOsVersionInfoExW) -> i32 = unsafe { std::mem::transmute::<*const c_void, _>(proc as *const c_void) };
    let mut info: RtlOsVersionInfoExW = unsafe { std::mem::zeroed() };
    info.os_version_info_size = std::mem::size_of::<RtlOsVersionInfoExW>() as u32;
    if unsafe { func(&mut info) } == 0 {
        Some((info.major_version, info.minor_version, info.build_number))
    } else {
        None
    }
}

fn wine_version() -> Option<String> {
    let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) };
    if ntdll.is_null() {
        return None;
    }
    let proc = unsafe { GetProcAddress(ntdll, s!("wine_get_version")) }?;
    let func: unsafe extern "C" fn() -> *const c_char = unsafe { std::mem::transmute::<*const c_void, _>(proc as *const c_void) };
    let ptr = unsafe { func() };
    if ptr.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn classify_windows_product(major: u32, minor: u32, build: u32, registry_product: Option<&str>) -> String {
    if major == 10 && minor == 0 {
        if build >= 22000 {
            if let Some(raw) = registry_product {
                if raw.contains("Windows 10") {
                    return raw.replacen("Windows 10", "Windows 11", 1);
                }
                if !raw.is_empty() {
                    return raw.to_string();
                }
            }
            return "Windows 11".into();
        }
        if let Some(raw) = registry_product.filter(|s| !s.is_empty()) {
            return raw.to_string();
        }
        return "Windows 10".into();
    }
    if let Some(raw) = registry_product.filter(|s| !s.is_empty()) {
        return raw.to_string();
    }
    format!("Windows {major}.{minor}")
}

fn native_arch() -> &'static str {
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    unsafe { GetNativeSystemInfo(&mut info) };
    match unsafe { info.Anonymous.Anonymous.wProcessorArchitecture } {
        PROCESSOR_ARCHITECTURE_AMD64 => "x64",
        PROCESSOR_ARCHITECTURE_ARM64 => "ARM64",
        PROCESSOR_ARCHITECTURE_INTEL => "x86",
        _ => "unknown",
    }
}

fn collect_os() -> OsInfo {
    const CURRENT_VERSION: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let (major, minor, build) = rtl_get_version().unwrap_or((0, 0, 0));
    let reg_product = reg_string(CURRENT_VERSION, w!("ProductName"));
    let display_version = reg_string(CURRENT_VERSION, w!("DisplayVersion")).or_else(|| reg_string(CURRENT_VERSION, w!("ReleaseId")));
    let ubr = reg_dword(CURRENT_VERSION, w!("UBR"));
    OsInfo {
        product: classify_windows_product(major, minor, build, reg_product.as_deref()),
        major,
        minor,
        build,
        ubr,
        display_version,
        arch: native_arch(),
        wine_version: wine_version(),
    }
}

// --- CPU collection ---

#[cfg(target_arch = "x86_64")]
fn cpuid_brand_string() -> Option<String> {
    use std::arch::x86_64::__cpuid;
    let max_ext = __cpuid(0x8000_0000).eax;
    if max_ext < 0x8000_0004 {
        return None;
    }
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002..=0x8000_0004 {
        let r = __cpuid(leaf);
        bytes.extend_from_slice(&r.eax.to_le_bytes());
        bytes.extend_from_slice(&r.ebx.to_le_bytes());
        bytes.extend_from_slice(&r.ecx.to_le_bytes());
        bytes.extend_from_slice(&r.edx.to_le_bytes());
    }
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let cleaned = String::from_utf8_lossy(&bytes[..nul]).split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

#[cfg(not(target_arch = "x86_64"))]
fn cpuid_brand_string() -> Option<String> {
    None
}

struct CpuTopology {
    physical_cores: u32,
    logical_cores: u32,
    hybrid_cores: Option<HybridCores>,
    l3_cache_bytes: Option<u64>,
}

fn collect_cpu_topology() -> CpuTopology {
    use windows_sys::Win32::System::SystemInformation::{CACHE_RELATIONSHIP, GROUP_AFFINITY, PROCESSOR_RELATIONSHIP};

    const HEADER_SIZE: usize = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
    let mut physical = 0u32;
    let mut logical = 0u32;
    let mut efficiency_classes: Vec<u8> = Vec::new();
    let mut l3_total = 0u64;

    if let Some((buf, byte_len)) = query_logical_processor_info(RelationProcessorCore) {
        let bytes = &as_u8_slice(&buf)[..byte_len];
        let mut offset = 0usize;
        while offset + HEADER_SIZE <= bytes.len() {
            let relationship = i32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"));
            let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().expect("4 bytes")) as usize;
            if size < HEADER_SIZE || offset + size > bytes.len() {
                break;
            }
            if relationship == RelationProcessorCore && size >= HEADER_SIZE + std::mem::size_of::<PROCESSOR_RELATIONSHIP>() {
                physical += 1;
                let proc = unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(offset + HEADER_SIZE).cast::<PROCESSOR_RELATIONSHIP>()) };
                efficiency_classes.push(proc.EfficiencyClass);
                let group_count = proc.GroupCount as usize;
                let first_mask_off = offset + HEADER_SIZE + std::mem::offset_of!(PROCESSOR_RELATIONSHIP, GroupMask);
                let ga_size = std::mem::size_of::<GROUP_AFFINITY>();
                for g in 0..group_count {
                    let ga_off = first_mask_off + g * ga_size;
                    if ga_off + ga_size <= offset + size {
                        let ga = unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(ga_off).cast::<GROUP_AFFINITY>()) };
                        logical += ga.Mask.count_ones();
                    }
                }
            }
            offset += size;
        }
    }

    if let Some((buf, byte_len)) = query_logical_processor_info(RelationCache) {
        let bytes = &as_u8_slice(&buf)[..byte_len];
        let mut offset = 0usize;
        while offset + HEADER_SIZE <= bytes.len() {
            let relationship = i32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"));
            let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().expect("4 bytes")) as usize;
            if size < HEADER_SIZE || offset + size > bytes.len() {
                break;
            }
            if relationship == RelationCache && size >= HEADER_SIZE + std::mem::size_of::<CACHE_RELATIONSHIP>() {
                let cache = unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(offset + HEADER_SIZE).cast::<CACHE_RELATIONSHIP>()) };
                if cache.Level == 3 && (cache.Type == CacheUnified || cache.Type == CacheData) {
                    l3_total = l3_total.saturating_add(u64::from(cache.CacheSize));
                }
            }
            offset += size;
        }
    }

    let hybrid_cores = classify_hybrid_cores(&efficiency_classes);
    let fallback_logical = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    if logical == 0 {
        logical = fallback_logical;
    }
    if physical == 0 {
        physical = logical;
    }
    CpuTopology { physical_cores: physical, logical_cores: logical, hybrid_cores, l3_cache_bytes: (l3_total > 0).then_some(l3_total) }
}

fn classify_hybrid_cores(classes: &[u8]) -> Option<HybridCores> {
    let min = *classes.iter().min()?;
    let max = *classes.iter().max()?;
    if min == max {
        return None;
    }
    let performance = classes.iter().filter(|&&c| c == max).count() as u32;
    let efficiency = (classes.len() as u32).saturating_sub(performance);
    Some(HybridCores { performance, efficiency })
}

fn query_logical_processor_info(rel: windows_sys::Win32::System::SystemInformation::LOGICAL_PROCESSOR_RELATIONSHIP) -> Option<(Vec<u64>, usize)> {
    let mut len = 0u32;
    unsafe { GetLogicalProcessorInformationEx(rel, null_mut(), &mut len) };
    if len == 0 || len > 4 * 1024 * 1024 {
        return None;
    }
    let words = (len as usize).div_ceil(8);
    let mut buf = vec![0u64; words];
    let mut out_len = (words * 8) as u32;
    let ok = unsafe { GetLogicalProcessorInformationEx(rel, buf.as_mut_ptr().cast(), &mut out_len) };
    if ok == 0 {
        return None;
    }
    let byte_len = (out_len as usize).min(buf.len() * 8);
    Some((buf, byte_len))
}

fn as_u8_slice(words: &[u64]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), std::mem::size_of_val(words)) }
}

fn collect_cpu() -> CpuInfo {
    const CPU0: PCWSTR = w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0");
    let brand = cpuid_brand_string()
        .or_else(|| reg_string(CPU0, w!("ProcessorNameString")).map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown CPU".into());
    let base_mhz = reg_dword(CPU0, w!("~MHz")).filter(|&mhz| mhz > 0);
    let topo = collect_cpu_topology();
    CpuInfo {
        brand,
        physical_cores: topo.physical_cores,
        logical_cores: topo.logical_cores,
        hybrid_cores: topo.hybrid_cores,
        l3_cache_bytes: topo.l3_cache_bytes,
        base_mhz,
    }
}

// --- Memory collection ---

fn collect_memory() -> MemoryInfo {
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        MemoryInfo { total_phys_bytes: status.ullTotalPhys, avail_phys_bytes: status.ullAvailPhys, total_pagefile_bytes: status.ullTotalPageFile }
    } else {
        MemoryInfo { total_phys_bytes: 0, avail_phys_bytes: 0, total_pagefile_bytes: 0 }
    }
}

// --- Registry helpers ---

fn reg_string(subkey: PCWSTR, name: PCWSTR) -> Option<String> {
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut bytes = 0u32;
    let status = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, subkey, name, flags, null_mut(), null_mut(), &mut bytes) };
    if status != 0 || !(2..=4096).contains(&bytes) {
        return None;
    }
    let mut raw = vec![0u16; (bytes as usize).div_ceil(2)];
    let status = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, subkey, name, flags, null_mut(), raw.as_mut_ptr().cast(), &mut bytes) };
    if status != 0 {
        return None;
    }
    let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let text = String::from_utf16_lossy(&raw[..len]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn reg_dword(subkey: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut bytes = std::mem::size_of::<u32>() as u32;
    let status =
        unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, subkey, name, RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY, null_mut(), (&raw mut value).cast(), &mut bytes) };
    (status == 0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_build_is_normalized_without_corrupting_server_names() {
        assert_eq!(classify_windows_product(10, 0, 26100, Some("Windows 10 Pro")), "Windows 11 Pro");
        assert_eq!(classify_windows_product(10, 0, 26100, Some("Windows Server 2025 Standard")), "Windows Server 2025 Standard");
        assert_eq!(classify_windows_product(10, 0, 19045, Some("Windows 10 Pro")), "Windows 10 Pro");
        assert_eq!(classify_windows_product(10, 0, 22631, None), "Windows 11");
    }

    #[test]
    fn hybrid_core_classification_distinguishes_uniform_and_heterogeneous_cpus() {
        assert_eq!(classify_hybrid_cores(&[0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(classify_hybrid_cores(&[1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0]), Some(HybridCores { performance: 6, efficiency: 8 }));
        assert_eq!(classify_hybrid_cores(&[]), None);
    }

    #[test]
    fn size_and_cache_formatting_handles_sub_mib_and_gib_boundaries() {
        assert_eq!(format_gib_mib(0), "0 MiB");
        assert_eq!(format_gib_mib(512 * 1024 * 1024), "512 MiB");
        assert_eq!(format_gib_mib(1024 * 1024 * 1024), "1.0 GiB");
        assert_eq!(format_cache_bytes(512 * 1024), "512 KiB");
        assert_eq!(format_cache_bytes(32 * 1024 * 1024), "32 MiB");
    }

    #[test]
    fn hardware_snapshot_formats_report_log_and_minimal_d3d9_cleanly() {
        let mut snap = HardwareSnapshot {
            os: OsInfo {
                product: "Windows 11 Pro".into(),
                major: 10,
                minor: 0,
                build: 26100,
                ubr: Some(2605),
                display_version: Some("24H2".into()),
                arch: "x64",
                wine_version: None,
            },
            cpu: CpuInfo {
                brand: "AMD Ryzen 7 7800X3D 8-Core Processor".into(),
                physical_cores: 8,
                logical_cores: 16,
                hybrid_cores: None,
                l3_cache_bytes: Some(96 * 1024 * 1024),
                base_mhz: Some(4200),
            },
            memory: MemoryInfo {
                total_phys_bytes: 32 * 1024 * 1024 * 1024,
                avail_phys_bytes: 20 * 1024 * 1024 * 1024,
                total_pagefile_bytes: 36 * 1024 * 1024 * 1024,
            },
            gpus: vec![GpuAdapterInfo {
                description: "NVIDIA GeForce RTX 4070".into(),
                vendor_id: 0x10de,
                device_id: 0x2786,
                dedicated_vram_bytes: 12 * 1024 * 1024 * 1024,
                shared_mem_bytes: 16 * 1024 * 1024 * 1024,
                luid: AdapterLuid { low: 1, high: 0 },
                software: false,
            }],
            d3d9: Some(D3d9AdapterInfo {
                adapter_ordinal: 0,
                description: "NVIDIA GeForce RTX 4070".into(),
                driver: "nvldumdx.dll".into(),
                driver_version: [32, 0, 15, 6094],
                vendor_id: 0x10de,
                device_id: 0x2786,
                luid: Some(AdapterLuid { low: 1, high: 0 }),
                backbuffer: Some(BackbufferSize { width: 2560, height: 1440 }),
                windowed: Some(true),
                refresh_hz: 144,
                vsync: Some(false),
            }),
        };
        let lines = snap.report_lines();
        assert_eq!(lines[0], "OS: Windows 11 Pro 24H2 (build 10.0.26100.2605, x64)");
        assert_eq!(lines[1], "CPU: AMD Ryzen 7 7800X3D 8-Core Processor (8C/16T, L3 96 MiB, 4200 MHz base)");
        assert!(lines[2].starts_with("Memory: 32.0 GiB total (20.0 GiB available at startup"));
        assert!(lines[3].contains("NVIDIA GeForce RTX 4070"));
        assert!(lines[4].contains("2560x1440 windowed, 144Hz, vsync=off"));

        let minimal_d3d9 = D3d9AdapterInfo {
            adapter_ordinal: 0,
            description: "Basic".into(),
            driver: String::new(),
            driver_version: [1, 2, 3, 4],
            vendor_id: 0x1414,
            device_id: 0x008c,
            luid: None,
            backbuffer: None,
            windowed: None,
            refresh_hz: 0,
            vsync: None,
        };
        assert_eq!(minimal_d3d9.format_line(), "Basic (adapter 0, 1414:008c, driver 1.2.3.4)");

        snap.os.wine_version = Some("9.0".into());
        snap.gpus = vec![GpuAdapterInfo { software: true, ..snap.gpus[0].clone() }];
        let summary = snap.log_summary();
        assert!(summary.contains("[Wine/Proton 9.0]"));
        assert!(summary.contains("[software]"));
    }

    #[test]
    fn live_hardware_collection_returns_sane_host_values() {
        let snap = HardwareSnapshot::collect();
        assert!(!snap.cpu.brand.is_empty());
        assert!(snap.cpu.logical_cores >= 1);
        assert!(snap.cpu.physical_cores >= 1);
        assert!(snap.cpu.physical_cores <= snap.cpu.logical_cores);
        assert!(snap.memory.total_phys_bytes > 0);
        assert!(!snap.log_summary().is_empty());
    }
}

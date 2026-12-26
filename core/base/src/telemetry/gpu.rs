//! Low-overhead GPU enumeration, per-process VRAM queries (DXGI 1.4), and
//! per-engine GPU utilization counters (`gdi32.dll!D3DKMTQueryStatistics`).
//!
//! All queries are best-effort and isolated from the game's Direct3D 9 device:
//! DXGI creates its own lightweight factory on the telemetry background thread,
//! and `D3DKMTQueryStatistics` reads kernel scheduler counters directly from
//! `dxgkrnl.sys` without touching PDH wildcard paths or WMI.
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::core::Interface;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, IDXGIFactory4, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows_sys::core::{s, w};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Locally unique identifier for a Windows display adapter (`LUID`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AdapterLuid {
    pub low: u32,
    pub high: i32,
}

impl AdapterLuid {
    pub const fn is_zero(self) -> bool {
        self.low == 0 && self.high == 0
    }

    fn to_win32(self) -> LUID {
        LUID { LowPart: self.low, HighPart: self.high }
    }
}

/// Static information about one DXGI display adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuAdapterInfo {
    pub description: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_vram_bytes: u64,
    pub shared_mem_bytes: u64,
    pub luid: AdapterLuid,
    pub software: bool,
}

/// Per-process local video memory snapshot for one DXGI adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemorySample {
    pub local_usage_bytes: u64,
    pub local_budget_bytes: u64,
}

/// Cumulative running times (in 100-nanosecond intervals) for one GPU engine
/// node. Each channel is `None` when the kernel query failed or was refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuNodeTimes {
    pub global_100ns: Option<u64>,
    pub process_100ns: Option<u64>,
}

/// Raw cumulative engine running times for all nodes of one GPU adapter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuNodeSnapshot {
    pub luid: AdapterLuid,
    pub nodes: Vec<GpuNodeTimes>,
}

/// Enumerates all DXGI adapters visible to the process.
pub fn enumerate_adapters() -> Vec<GpuAdapterInfo> {
    let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for index in 0..32u32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let description = utf16z_to_string(&desc.Description);
        let software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        out.push(GpuAdapterInfo {
            description,
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
            shared_mem_bytes: desc.SharedSystemMemory as u64,
            luid: AdapterLuid { low: desc.AdapterLuid.LowPart, high: desc.AdapterLuid.HighPart },
            software,
        });
    }
    out
}

/// Picks the best initial adapter LUID before D3D9 reports its active adapter:
/// prefers the non-software adapter with the largest dedicated VRAM.
pub fn default_adapter_luid(adapters: &[GpuAdapterInfo]) -> Option<AdapterLuid> {
    adapters
        .iter()
        .filter(|a| !a.software && !a.luid.is_zero())
        .max_by_key(|a| a.dedicated_vram_bytes)
        .or_else(|| adapters.iter().find(|a| !a.luid.is_zero()))
        .map(|a| a.luid)
}

/// Matches a Direct3D 9 adapter identity to an enumerated DXGI adapter's LUID
/// when `IDirect3D9Ex::GetAdapterLUID` is unavailable.
pub fn match_adapter_luid(adapters: &[GpuAdapterInfo], vendor_id: u32, device_id: u32, description: &str) -> Option<AdapterLuid> {
    if let Some(found) =
        adapters.iter().find(|a| !a.luid.is_zero() && a.vendor_id == vendor_id && a.device_id == device_id && a.description.eq_ignore_ascii_case(description))
    {
        return Some(found.luid);
    }
    if let Some(found) = adapters.iter().find(|a| !a.luid.is_zero() && a.vendor_id == vendor_id && a.device_id == device_id) {
        return Some(found.luid);
    }
    adapters.iter().find(|a| !a.luid.is_zero() && a.description.eq_ignore_ascii_case(description)).map(|a| a.luid)
}

/// Reusable handle to DXGI 1.4 (`IDXGIAdapter3`) + `D3DKMTQueryStatistics`
/// kept strictly on the telemetry background thread.
pub struct GpuSampler {
    factory4: Option<IDXGIFactory4>,
    current_luid: Option<AdapterLuid>,
    adapter3: Option<IDXGIAdapter3>,
    node_count: u32,
}

impl GpuSampler {
    pub fn new(initial_luid: Option<AdapterLuid>) -> Self {
        let factory4 = unsafe { CreateDXGIFactory1::<IDXGIFactory4>() }.ok();
        let mut sampler = Self { factory4, current_luid: None, adapter3: None, node_count: 0 };
        if let Some(luid) = initial_luid {
            sampler.set_target_luid(luid);
        }
        sampler
    }

    /// Switches the monitored adapter when D3D9 reveals the game's real GPU.
    pub fn set_target_luid(&mut self, luid: AdapterLuid) {
        if luid.is_zero() || self.current_luid == Some(luid) {
            return;
        }
        self.current_luid = Some(luid);
        self.adapter3 = self.factory4.as_ref().and_then(|f| {
            let adapter: IDXGIAdapter3 = unsafe { f.EnumAdapterByLuid(luid.to_win32()) }.ok()?;
            Some(adapter)
        });
        // Fallback when `IDXGIFactory4` is missing (older Windows / Wine):
        // match by LUID through `IDXGIFactory1::EnumAdapters1` + `cast`.
        if self.adapter3.is_none() {
            if let Ok(factory1) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
                for index in 0..32u32 {
                    let Ok(a1) = (unsafe { factory1.EnumAdapters1(index) }) else {
                        break;
                    };
                    if let Ok(desc) = unsafe { a1.GetDesc1() } {
                        if desc.AdapterLuid.LowPart == luid.low && desc.AdapterLuid.HighPart == luid.high {
                            self.adapter3 = a1.cast::<IDXGIAdapter3>().ok();
                            break;
                        }
                    }
                }
            }
        }
        self.node_count = query_adapter_node_count(luid).unwrap_or(0).min(MAX_GPU_NODES);
    }

    pub fn target_luid(&self) -> Option<AdapterLuid> {
        self.current_luid
    }

    /// Queries current process local VRAM usage & OS budget via DXGI 1.4.
    pub fn query_memory(&self) -> Option<GpuMemorySample> {
        let adapter = self.adapter3.as_ref()?;
        let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local) }.ok()?;
        Some(GpuMemorySample { local_usage_bytes: local.CurrentUsage, local_budget_bytes: local.Budget })
    }

    /// Queries cumulative engine running times for every node of the active
    /// adapter via `gdi32.dll!D3DKMTQueryStatistics`. Returns `None` if no
    /// node query succeeded.
    pub fn query_node_times(&self) -> Option<GpuNodeSnapshot> {
        let luid = self.current_luid?;
        if self.node_count == 0 {
            return None;
        }
        let query_fn = d3dkmt_query_statistics()?;
        let process = unsafe { GetCurrentProcess() };
        let mut nodes = Vec::with_capacity(self.node_count as usize);
        let mut any_ok = false;
        for node_id in 0..self.node_count {
            let global_100ns = query_node_running_time(query_fn, luid, node_id);
            let process_100ns = query_process_node_running_time(query_fn, luid, process, node_id);
            if global_100ns.is_some() || process_100ns.is_some() {
                any_ok = true;
            }
            nodes.push(GpuNodeTimes { global_100ns, process_100ns });
        }
        any_ok.then_some(GpuNodeSnapshot { luid, nodes })
    }
}

// --- D3DKMTQueryStatistics FFI (Windows SDK shared/d3dkmthk.h, x86_64) ---

const MAX_GPU_NODES: u32 = 64;
const D3DKMT_QUERYSTATISTICS_ADAPTER: u32 = 0;
const D3DKMT_QUERYSTATISTICS_NODE: u32 = 5;
const D3DKMT_QUERYSTATISTICS_PROCESS_NODE: u32 = 6;
/// Byte size of `D3DKMT_QUERYSTATISTICS_RESULT` on x86_64 (`0x328 - 0x18 - 0x08`).
const D3DKMT_RESULT_BYTES: usize = 0x308;

#[repr(C)]
#[derive(Clone, Copy)]
struct D3dkmtLuid {
    low_part: u32,
    high_part: i32,
}

/// Exact x86_64 ABI layout of `D3DKMT_QUERYSTATISTICS` (`sizeof == 0x328`,
/// verified by `C_ASSERT(sizeof(D3DKMT_QUERYSTATISTICS) == 0x328)` in
/// Windows SDK `shared/d3dkmthk.h`).
#[repr(C, align(8))]
struct D3dkmtQueryStatistics {
    kind: u32,
    adapter_luid: D3dkmtLuid,
    _pad0: u32,
    process: HANDLE,
    result: [u8; D3DKMT_RESULT_BYTES],
    query_param: u32,
    _pad1: u32,
}

const _: () = assert!(std::mem::size_of::<D3dkmtQueryStatistics>() == 0x328);

impl D3dkmtQueryStatistics {
    fn new(kind: u32, luid: AdapterLuid, process: HANDLE, query_param: u32) -> Self {
        Self {
            kind,
            adapter_luid: D3dkmtLuid { low_part: luid.low, high_part: luid.high },
            _pad0: 0,
            process,
            result: [0u8; D3DKMT_RESULT_BYTES],
            query_param,
            _pad1: 0,
        }
    }

    fn result_u32(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.result[offset..offset + 4].try_into().expect("4 bytes"))
    }

    fn result_i64(&self, offset: usize) -> i64 {
        i64::from_le_bytes(self.result[offset..offset + 8].try_into().expect("8 bytes"))
    }
}

/// Although `d3dkmthk.h` declares the parameter as `CONST D3DKMT_QUERYSTATISTICS*`,
/// `dxgkrnl.sys` writes the output into `QueryResult`; use `*mut` so Rust's
/// aliasing rules accurately reflect kernel mutation.
type D3dkmtQueryStatisticsFn = unsafe extern "system" fn(*mut D3dkmtQueryStatistics) -> i32;

fn d3dkmt_query_statistics() -> Option<D3dkmtQueryStatisticsFn> {
    static FN: OnceLock<Option<D3dkmtQueryStatisticsFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let mut module = unsafe { GetModuleHandleW(w!("gdi32.dll")) };
        if module.is_null() {
            module = unsafe { LoadLibraryW(w!("gdi32.dll")) };
        }
        if module.is_null() {
            return None;
        }
        let proc = unsafe { GetProcAddress(module, s!("D3DKMTQueryStatistics")) }?;
        let ptr: *const c_void = proc as *const c_void;
        // Safety: `D3DKMTQueryStatistics` is exported from `gdi32.dll` with the
        // `NTSTATUS APIENTRY (D3DKMT_QUERYSTATISTICS*)` calling convention and
        // writes its output into `QueryResult`.
        Some(unsafe { std::mem::transmute::<*const c_void, D3dkmtQueryStatisticsFn>(ptr) })
    })
}

fn query_adapter_node_count(luid: AdapterLuid) -> Option<u32> {
    let query_fn = d3dkmt_query_statistics()?;
    let mut query = D3dkmtQueryStatistics::new(D3DKMT_QUERYSTATISTICS_ADAPTER, luid, std::ptr::null_mut(), 0);
    let status = unsafe { query_fn(&raw mut query) };
    if status < 0 {
        return None;
    }
    // `D3DKMT_QUERYSTATISTICS_ADAPTER_INFORMATION.NodeCount` sits at offset 4
    // (immediately after `NbSegments: u32`).
    Some(query.result_u32(4))
}

fn query_node_running_time(query_fn: D3dkmtQueryStatisticsFn, luid: AdapterLuid, node_id: u32) -> Option<u64> {
    let mut query = D3dkmtQueryStatistics::new(D3DKMT_QUERYSTATISTICS_NODE, luid, std::ptr::null_mut(), node_id);
    let status = unsafe { query_fn(&raw mut query) };
    if status < 0 {
        return None;
    }
    // `D3DKMT_QUERYSTATISTICS_NODE_INFORMATION.GlobalInformation.RunningTime`
    // sits at offset 0 of `QueryResult`.
    u64::try_from(query.result_i64(0)).ok()
}

fn query_process_node_running_time(query_fn: D3dkmtQueryStatisticsFn, luid: AdapterLuid, process: HANDLE, node_id: u32) -> Option<u64> {
    let mut query = D3dkmtQueryStatistics::new(D3DKMT_QUERYSTATISTICS_PROCESS_NODE, luid, process, node_id);
    let status = unsafe { query_fn(&raw mut query) };
    if status < 0 {
        return None;
    }
    // `D3DKMT_QUERYSTATISTICS_PROCESS_NODE_INFORMATION.RunningTime` sits at
    // offset 0 of `QueryResult`.
    u64::try_from(query.result_i64(0)).ok()
}

fn utf16z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d3dkmt_query_statistics_matches_windows_sdk_x64_abi() {
        assert_eq!(std::mem::size_of::<D3dkmtQueryStatistics>(), 0x328);
        assert_eq!(std::mem::offset_of!(D3dkmtQueryStatistics, kind), 0x00);
        assert_eq!(std::mem::offset_of!(D3dkmtQueryStatistics, adapter_luid), 0x04);
        assert_eq!(std::mem::offset_of!(D3dkmtQueryStatistics, process), 0x10);
        assert_eq!(std::mem::offset_of!(D3dkmtQueryStatistics, result), 0x18);
        assert_eq!(std::mem::offset_of!(D3dkmtQueryStatistics, query_param), 0x320);
    }

    #[test]
    fn default_and_matched_adapter_selection_prefers_discrete_and_handles_edge_cases() {
        let igpu = GpuAdapterInfo {
            description: "Intel(R) UHD Graphics".into(),
            vendor_id: 0x8086,
            device_id: 0x4680,
            dedicated_vram_bytes: 128 * 1024 * 1024,
            shared_mem_bytes: 16 * 1024 * 1024 * 1024,
            luid: AdapterLuid { low: 1, high: 0 },
            software: false,
        };
        let dgpu = GpuAdapterInfo {
            description: "NVIDIA GeForce RTX 4080".into(),
            vendor_id: 0x10de,
            device_id: 0x2704,
            dedicated_vram_bytes: 16 * 1024 * 1024 * 1024,
            shared_mem_bytes: 16 * 1024 * 1024 * 1024,
            luid: AdapterLuid { low: 2, high: 0 },
            software: false,
        };
        let warp = GpuAdapterInfo {
            description: "Microsoft Basic Render Driver".into(),
            vendor_id: 0x1414,
            device_id: 0x008c,
            dedicated_vram_bytes: 0,
            shared_mem_bytes: 16 * 1024 * 1024 * 1024,
            luid: AdapterLuid { low: 3, high: 0 },
            software: true,
        };
        let zero_luid = GpuAdapterInfo { luid: AdapterLuid::default(), ..dgpu.clone() };

        let list = [igpu.clone(), dgpu.clone(), warp.clone()];
        assert_eq!(default_adapter_luid(&list), Some(dgpu.luid));
        assert_eq!(default_adapter_luid(std::slice::from_ref(&warp)), Some(warp.luid), "falls back to software adapter when no hardware adapter exists");
        assert_eq!(default_adapter_luid(&[]), None);
        assert_eq!(default_adapter_luid(&[zero_luid]), None);

        assert_eq!(match_adapter_luid(&list, 0x8086, 0x4680, "Intel(R) UHD Graphics"), Some(igpu.luid));
        assert_eq!(match_adapter_luid(&list, 0x10de, 0x2704, "other"), Some(dgpu.luid));
        assert_eq!(match_adapter_luid(&list, 0, 0, "nvidia geforce rtx 4080"), Some(dgpu.luid), "description-only fallback");
        assert_eq!(match_adapter_luid(&list, 0, 0, "Unknown GPU"), None);
    }

    #[test]
    fn live_dxgi_and_d3dkmt_queries_work_without_panicking() {
        let adapters = enumerate_adapters();
        if let Some(luid) = default_adapter_luid(&adapters) {
            let sampler = GpuSampler::new(Some(luid));
            let _mem = sampler.query_memory();
            let nodes = sampler.query_node_times();
            if let Some(snap) = nodes {
                assert_eq!(snap.luid, luid);
                assert!(!snap.nodes.is_empty());
                assert!(snap.nodes.iter().any(|n| n.global_100ns.is_some() || n.process_100ns.is_some()));
            }
        }
    }
}

//! Local hardware inventory and low-overhead runtime CPU/GPU/memory load
//! telemetry.
//!
//! Hardware details are collected once on a low-priority background thread at
//! startup (and augmented when the game creates its Direct3D 9 device), written
//! to `core.log` and `report.txt`, and carried along in manual troubleshooting
//! archives. Runtime load is sampled every 5 seconds on that same background
//! thread with fixed O(1) memory, logging a rolled-up summary to `core.log`
//! every 60 seconds and maintaining a full-run distribution for `report.txt`.
//! Nothing is sent over the network.
pub mod gpu;
pub mod hardware;
pub mod load;

pub use gpu::{AdapterLuid, GpuAdapterInfo, GpuMemorySample, GpuNodeTimes};
pub use hardware::{BackbufferSize, D3d9AdapterInfo, HardwareSnapshot, HybridCores};
pub use load::{LoadAccumulator, LoadSample, ThreadCpuSample};

use crate::{heap, threads, ShutdownGate, WorkerThreadGuard};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetSystemTimes, GetThreadTimes, OpenThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    THREAD_QUERY_LIMITED_INFORMATION,
};

/// Background sampling cadence. Five seconds keeps kernel query overhead
/// negligible (< 0.2 ms per sample on a below-normal-priority thread) while
/// still capturing multi-second CPU/GPU spikes during gameplay.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
/// Number of 5-second samples rolled up into each periodic `core.log` line (~60s).
const WINDOW_SAMPLES: u64 = 12;

/// Formatted hardware and runtime-load sections for `report.txt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportSections {
    pub hardware: Vec<String>,
    pub load: Vec<String>,
}

struct TelemetryState {
    hardware: Option<HardwareSnapshot>,
    pending_d3d9: Option<D3d9AdapterInfo>,
    run_load: LoadAccumulator,
}

impl TelemetryState {
    const fn new() -> Self {
        Self { hardware: None, pending_d3d9: None, run_load: LoadAccumulator::new() }
    }
}

struct Control {
    started: bool,
    stop: bool,
    pending_luid: Option<AdapterLuid>,
    refresh_report: bool,
}

static STATE: Mutex<TelemetryState> = Mutex::new(TelemetryState::new());
static CONTROL: Mutex<Control> = Mutex::new(Control { started: false, stop: false, pending_luid: None, refresh_report: false });
static WAKE: Condvar = Condvar::new();
static GATE: ShutdownGate = ShutdownGate::new();

/// Starts the one-time hardware inventory and low-priority background load
/// sampler (idempotent).
pub fn start() {
    {
        let mut ctrl = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.started || ctrl.stop || GATE.is_shutting_down() {
            return;
        }
        ctrl.started = true;
    }
    let spawned = std::thread::Builder::new().name("harmony-telemetry".into()).spawn(background_main);
    if let Err(e) = spawned {
        log!("telemetry: failed to spawn background thread: {e}");
        let mut ctrl = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
        ctrl.started = false;
    }
}

/// Records the active Direct3D 9 adapter observed by `core/render` on the first
/// presented frame (or after a device reset). Non-blocking: safe to call once
/// from the main thread without performing DXGI or kernel queries.
pub fn record_d3d9_adapter(mut info: D3d9AdapterInfo) {
    let mut resolved_luid = info.luid.filter(|l| !l.is_zero());
    let should_log;
    {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hw) = state.hardware.as_mut() {
            if resolved_luid.is_none() {
                resolved_luid = gpu::match_adapter_luid(&hw.gpus, info.vendor_id, info.device_id, &info.description);
                info.luid = resolved_luid;
            }
            should_log = hw.d3d9.as_ref() != Some(&info);
            hw.d3d9 = Some(info.clone());
        } else {
            should_log = state.pending_d3d9.as_ref() != Some(&info);
            state.pending_d3d9 = Some(info.clone());
        }
    }
    if should_log {
        crate::log::event(format_args!("hardware: active D3D9 GPU: {}", info.format_line()));
    }
    if resolved_luid.is_some() || should_log {
        let mut ctrl = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(luid) = resolved_luid {
            ctrl.pending_luid = Some(luid);
        }
        if should_log {
            ctrl.refresh_report = true;
        }
        WAKE.notify_all();
    }
}

/// Returns formatted hardware and runtime-load sections for `report.txt`.
pub fn report_sections() -> ReportSections {
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let hardware = match (&state.hardware, &state.pending_d3d9) {
        (Some(hw), _) => hw.report_lines(),
        (None, Some(d3d9)) => vec![format!("Active D3D9 GPU: {}", d3d9.format_line())],
        (None, None) => Vec::new(),
    };
    let load = state.run_load.format_report_lines();
    ReportSections { hardware, load }
}

/// Signals the background sampler to stop without waiting (called early in
/// shutdown so it finishes concurrently with engine teardown).
pub fn begin_shutdown() {
    GATE.begin_shutdown();
    let mut ctrl = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    ctrl.stop = true;
    WAKE.notify_all();
}

/// Signals shutdown and waits up to `limit` for the background thread to flush
/// its final window and exit cleanly.
pub fn shutdown(limit: Duration) -> bool {
    begin_shutdown();
    GATE.shutdown_and_wait(limit)
}

fn background_main() {
    let _worker = WorkerThreadGuard::register(threads::thread_id());
    let Some(_lease) = GATE.try_enter() else {
        return;
    };
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }

    // 1. Collect one-time hardware inventory off the game's startup critical path.
    let mut hw = HardwareSnapshot::collect();
    let logical_cores = hw.cpu.logical_cores.max(1);
    let initial_luid;
    let hw_summary;
    {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut d3d9) = state.pending_d3d9.take() {
            if d3d9.luid.is_none_or(AdapterLuid::is_zero) {
                d3d9.luid = gpu::match_adapter_luid(&hw.gpus, d3d9.vendor_id, d3d9.device_id, &d3d9.description);
            }
            initial_luid = d3d9.luid.filter(|l| !l.is_zero()).or_else(|| gpu::default_adapter_luid(&hw.gpus));
            hw.d3d9 = Some(d3d9);
        } else {
            initial_luid = gpu::default_adapter_luid(&hw.gpus);
        }
        hw_summary = hw.log_summary();
        state.hardware = Some(hw);
    }
    if GATE.is_shutting_down() {
        return;
    }
    crate::log::event(format_args!("hardware: {hw_summary}"));
    crate::report::write();

    if GATE.is_shutting_down() {
        return;
    }

    // 2. Initialize GPU sampler and baseline counters.
    let mut gpu_sampler = gpu::GpuSampler::new(initial_luid);
    let mut thread_handles = TrackedThreads::default();
    let mut prev_at = Instant::now();
    let mut prev_raw = read_raw_sample(&mut thread_handles, &gpu_sampler, logical_cores);
    let mut window = LoadAccumulator::new();

    // 3. Low-frequency background loop; wakes immediately on shutdown or adapter switch.
    let mut next_due = prev_at + SAMPLE_INTERVAL;
    loop {
        let mut switched_luid = None;
        let mut refresh_report = false;
        let mut stopping = false;
        {
            let mut ctrl = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if ctrl.stop {
                    stopping = true;
                    break;
                }
                if ctrl.pending_luid.is_some() || ctrl.refresh_report {
                    switched_luid = ctrl.pending_luid.take();
                    refresh_report = std::mem::take(&mut ctrl.refresh_report);
                    break;
                }
                let now = Instant::now();
                let wait = next_due.saturating_duration_since(now);
                if wait.is_zero() {
                    break;
                }
                let (guard, _) = WAKE.wait_timeout(ctrl, wait).unwrap_or_else(|e| e.into_inner());
                ctrl = guard;
            }
        }

        if stopping {
            if let Some(line) = window.format_window_line() {
                log!("{line}");
            }
            return;
        }

        if let Some(luid) = switched_luid {
            // Switch target adapter without modifying `prev_raw.gpu_nodes`:
            // `compute_sample` sees `p.luid != c.luid`, skips GPU utilization
            // for that single transition interval, and establishes a matching
            // baseline at `prev_raw = curr_raw` without distorting `elapsed`.
            gpu_sampler.set_target_luid(luid);
        }
        if refresh_report && !GATE.is_shutting_down() {
            crate::report::write();
        }
        if (switched_luid.is_some() || refresh_report) && Instant::now() < next_due {
            continue;
        }

        let now = Instant::now();
        let elapsed = now.saturating_duration_since(prev_at);
        let curr_raw = read_raw_sample(&mut thread_handles, &gpu_sampler, logical_cores);
        if let Some(sample) = load::compute_sample(&prev_raw, &curr_raw, elapsed) {
            window.record(&sample, elapsed);
            {
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                state.run_load.record(&sample, elapsed);
            }
            if window.samples() >= WINDOW_SAMPLES {
                if let Some(line) = window.format_window_line() {
                    log!("{line}");
                }
                window.reset();
            }
        }
        prev_at = now;
        prev_raw = curr_raw;
        next_due = now + SAMPLE_INTERVAL;
    }
}

/// Cached `THREAD_QUERY_LIMITED_INFORMATION` handle for one tracked OS thread.
#[derive(Default)]
struct CachedThreadHandle {
    tid: u32,
    handle: HANDLE,
}

impl CachedThreadHandle {
    fn query(&mut self, tid: u32) -> Option<ThreadCpuSample> {
        if tid == 0 {
            self.close();
            return None;
        }
        if self.tid != tid {
            self.close();
            let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
            if handle.is_null() {
                return None;
            }
            self.tid = tid;
            self.handle = handle;
        }
        if self.handle.is_null() {
            return None;
        }
        let zero = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero(), zero(), zero(), zero());
        if unsafe { GetThreadTimes(self.handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            self.close();
            return None;
        }
        if filetime_u64(exited) != 0 {
            self.close();
            return None;
        }
        Some(ThreadCpuSample { tid, created_100ns: filetime_u64(created), cpu_100ns: filetime_u64(kernel).saturating_add(filetime_u64(user)) })
    }

    fn close(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        self.tid = 0;
    }
}

impl Drop for CachedThreadHandle {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Default)]
struct TrackedThreads {
    main: CachedThreadHandle,
    sim: CachedThreadHandle,
}

fn filetime_u64(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

fn read_raw_sample(tracked: &mut TrackedThreads, gpu_sampler: &gpu::GpuSampler, logical_cores: u32) -> load::RawSample {
    let zero = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };

    let (mut sys_idle, mut sys_kernel, mut sys_user) = (zero(), zero(), zero());
    let system = (unsafe { GetSystemTimes(&mut sys_idle, &mut sys_kernel, &mut sys_user) } != 0).then(|| load::SystemCpuTimes {
        idle_100ns: filetime_u64(sys_idle),
        kernel_100ns: filetime_u64(sys_kernel),
        user_100ns: filetime_u64(sys_user),
    });

    let (mut p_created, mut p_exited, mut p_kernel, mut p_user) = (zero(), zero(), zero(), zero());
    let process = (unsafe { GetProcessTimes(GetCurrentProcess(), &mut p_created, &mut p_exited, &mut p_kernel, &mut p_user) } != 0)
        .then(|| load::ProcessCpuTimes { kernel_100ns: filetime_u64(p_kernel), user_100ns: filetime_u64(p_user) });

    let main_thread = tracked.main.query(threads::main_thread());
    let sim_thread = tracked.sim.query(threads::sim_thread());

    let cpu = load::CpuSnapshot { system, process, main_thread, sim_thread, logical_cores };

    let mut mem_status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    mem_status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let mem_ok = unsafe { GlobalMemoryStatusEx(&mut mem_status) } != 0;

    let mut pmc = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..unsafe { std::mem::zeroed() } };
    let pmc_ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, pmc.cb) } != 0;

    let memory = load::MemorySnapshot {
        sys_load_pct: if mem_ok { mem_status.dwMemoryLoad.min(100) as u8 } else { 0 },
        sys_avail_bytes: if mem_ok { mem_status.ullAvailPhys } else { 0 },
        proc_working_set_bytes: if pmc_ok { pmc.WorkingSetSize as u64 } else { 0 },
        proc_private_bytes: if pmc_ok { pmc.PrivateUsage as u64 } else { 0 },
        framework_heap_bytes: heap::live() as u64,
    };

    let gpu_mem = gpu_sampler.query_memory();
    let gpu_nodes = gpu_sampler.query_node_times();

    load::RawSample { cpu, memory, gpu_mem, gpu_nodes }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_raw_sample_reads_cpu_memory_and_optional_gpu_cleanly() {
        let hw = HardwareSnapshot::collect();
        let initial_luid = gpu::default_adapter_luid(&hw.gpus);
        let sampler = gpu::GpuSampler::new(initial_luid);
        let mut tracked = TrackedThreads::default();

        let t0 = Instant::now();
        let s0 = read_raw_sample(&mut tracked, &sampler, hw.cpu.logical_cores.max(1));
        std::thread::sleep(Duration::from_millis(60));
        let t1 = Instant::now();
        let s1 = read_raw_sample(&mut tracked, &sampler, hw.cpu.logical_cores.max(1));

        let derived = load::compute_sample(&s0, &s1, t1.saturating_duration_since(t0)).expect("valid 60ms sample");
        if let Some(sys_cpu) = derived.sys_cpu_pct {
            assert!((0.0..=100.0).contains(&sys_cpu));
        }
        if let Some(proc_cpu) = derived.proc_cpu_pct {
            assert!((0.0..=100.0).contains(&proc_cpu));
        }
        assert!(derived.proc_working_set_bytes > 0);
        assert!(derived.proc_private_bytes > 0);
        assert!(derived.sys_mem_avail_bytes > 0);
        if let Some(gpu_sys) = derived.gpu_sys_pct {
            assert!((0.0..=100.0).contains(&gpu_sys));
        }
        if let Some(gpu_proc) = derived.gpu_proc_pct {
            assert!((0.0..=100.0).contains(&gpu_proc));
        }
    }

    #[test]
    fn cached_thread_handle_tracks_current_thread_and_clears_on_zero() {
        let mut cache = CachedThreadHandle::default();
        let tid = threads::thread_id();
        let first = cache.query(tid).expect("current thread readable");
        let second = cache.query(tid).expect("cached handle still readable");
        assert_eq!(first.tid, tid);
        assert_eq!(first.created_100ns, second.created_100ns);
        assert!(second.cpu_100ns >= first.cpu_100ns);
        assert!(cache.query(0).is_none());
        assert!(cache.handle.is_null());
    }
}

//! Bounded CPU, GPU, and memory load calculation and aggregation.
//!
//! Pure arithmetic and fixed-size histograms live here, decoupled from Win32
//! syscalls so every delta formula, counter-reset guard, percentile, and log
//! formatting path is covered by deterministic unit tests.
use super::gpu::{GpuMemorySample, GpuNodeSnapshot};
use std::time::Duration;

/// Ignore delta intervals longer than this (e.g. system sleep/hibernation)
/// and re-establish the baseline instead of skewing utilization percentages.
pub const MAX_DELTA_GAP: Duration = Duration::from_secs(30);

/// Cumulative CPU time for one tracked OS thread, keyed by `(tid, created_100ns)`
/// so thread exit + TID reuse never produces a cross-thread delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadCpuSample {
    pub tid: u32,
    pub created_100ns: u64,
    pub cpu_100ns: u64,
}

/// Cumulative system-wide CPU times (in 100-nanosecond `FILETIME` units).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemCpuTimes {
    pub idle_100ns: u64,
    /// Includes idle time (as returned by Windows `GetSystemTimes`).
    pub kernel_100ns: u64,
    pub user_100ns: u64,
}

/// Cumulative process CPU times (in 100-nanosecond `FILETIME` units).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessCpuTimes {
    pub kernel_100ns: u64,
    pub user_100ns: u64,
}

/// Raw cumulative CPU ticks read at one sampling instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuSnapshot {
    pub system: Option<SystemCpuTimes>,
    pub process: Option<ProcessCpuTimes>,
    pub main_thread: Option<ThreadCpuSample>,
    pub sim_thread: Option<ThreadCpuSample>,
    pub logical_cores: u32,
}

/// Instantaneous system and process memory readings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemorySnapshot {
    pub sys_load_pct: u8,
    pub sys_avail_bytes: u64,
    pub proc_working_set_bytes: u64,
    pub proc_private_bytes: u64,
    pub framework_heap_bytes: u64,
}

/// One raw observation taken by the background sampler.
#[derive(Clone, Debug)]
pub struct RawSample {
    pub cpu: CpuSnapshot,
    pub memory: MemorySnapshot,
    pub gpu_mem: Option<GpuMemorySample>,
    pub gpu_nodes: Option<GpuNodeSnapshot>,
}

/// Derived utilization and memory metrics for one sampling interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadSample {
    pub sys_cpu_pct: Option<f32>,
    pub proc_cpu_pct: Option<f32>,
    pub proc_cpu_cores: Option<f32>,
    pub main_cpu_pct: Option<f32>,
    pub sim_cpu_pct: Option<f32>,
    pub gpu_sys_pct: Option<f32>,
    pub gpu_proc_pct: Option<f32>,
    pub vram_usage_bytes: Option<u64>,
    pub vram_budget_bytes: Option<u64>,
    pub sys_mem_load_pct: u8,
    pub sys_mem_avail_bytes: u64,
    pub proc_working_set_bytes: u64,
    pub proc_private_bytes: u64,
    pub framework_heap_bytes: u64,
}

/// Computes derived utilization metrics from two consecutive [`RawSample`]s
/// separated by `elapsed`. Returns `None` if the interval is zero, sub-100ns,
/// or exceeds [`MAX_DELTA_GAP`].
pub fn compute_sample(prev: &RawSample, curr: &RawSample, elapsed: Duration) -> Option<LoadSample> {
    if elapsed.is_zero() || elapsed > MAX_DELTA_GAP {
        return None;
    }
    let wall_100ns = (elapsed.as_nanos() / 100) as u64;
    if wall_100ns == 0 {
        return None;
    }

    let cores = curr.cpu.logical_cores.max(1) as f64;
    let sys_cpu_pct = match (prev.cpu.system, curr.cpu.system) {
        (Some(p), Some(c)) => {
            let d_idle = c.idle_100ns.saturating_sub(p.idle_100ns);
            let d_kern = c.kernel_100ns.saturating_sub(p.kernel_100ns);
            let d_user = c.user_100ns.saturating_sub(p.user_100ns);
            let sys_total = d_kern.saturating_add(d_user);
            if sys_total > 0 {
                let busy = sys_total.saturating_sub(d_idle);
                Some(((busy as f64 / sys_total as f64) * 100.0).clamp(0.0, 100.0) as f32)
            } else {
                None
            }
        }
        _ => None,
    };

    let (proc_cpu_pct, proc_cpu_cores) = match (prev.cpu.process, curr.cpu.process) {
        (Some(p), Some(c)) => {
            let d_proc = c.kernel_100ns.saturating_sub(p.kernel_100ns).saturating_add(c.user_100ns.saturating_sub(p.user_100ns));
            let proc_cores = (d_proc as f64 / wall_100ns as f64).clamp(0.0, cores);
            let proc_pct = ((proc_cores / cores) * 100.0).clamp(0.0, 100.0) as f32;
            (Some(proc_pct), Some(proc_cores as f32))
        }
        _ => (None, None),
    };

    let main_cpu_pct = thread_cpu_pct(prev.cpu.main_thread, curr.cpu.main_thread, wall_100ns);
    let sim_cpu_pct = thread_cpu_pct(prev.cpu.sim_thread, curr.cpu.sim_thread, wall_100ns);

    let (gpu_sys_pct, gpu_proc_pct) = match (&prev.gpu_nodes, &curr.gpu_nodes) {
        (Some(p), Some(c)) if p.luid == c.luid && p.nodes.len() == c.nodes.len() && !c.nodes.is_empty() => (
            max_node_util_pct(p.nodes.iter().map(|n| n.global_100ns), c.nodes.iter().map(|n| n.global_100ns), wall_100ns),
            max_node_util_pct(p.nodes.iter().map(|n| n.process_100ns), c.nodes.iter().map(|n| n.process_100ns), wall_100ns),
        ),
        _ => (None, None),
    };

    Some(LoadSample {
        sys_cpu_pct,
        proc_cpu_pct,
        proc_cpu_cores,
        main_cpu_pct,
        sim_cpu_pct,
        gpu_sys_pct,
        gpu_proc_pct,
        vram_usage_bytes: curr.gpu_mem.map(|m| m.local_usage_bytes),
        vram_budget_bytes: curr.gpu_mem.map(|m| m.local_budget_bytes),
        sys_mem_load_pct: curr.memory.sys_load_pct,
        sys_mem_avail_bytes: curr.memory.sys_avail_bytes,
        proc_working_set_bytes: curr.memory.proc_working_set_bytes,
        proc_private_bytes: curr.memory.proc_private_bytes,
        framework_heap_bytes: curr.memory.framework_heap_bytes,
    })
}

/// Computes the peak single-engine utilization across all GPU nodes for one
/// channel (global or process). Skips nodes where either sample failed; returns
/// `None` if no node had a valid pair or if any node counter went backwards
/// (indicating a TDR / adapter reset).
fn max_node_util_pct(prev: impl Iterator<Item = Option<u64>>, curr: impl Iterator<Item = Option<u64>>, wall_100ns: u64) -> Option<f32> {
    let mut max_delta = 0u64;
    let mut valid_pairs = 0usize;
    for (p, c) in prev.zip(curr) {
        let (Some(p), Some(c)) = (p, c) else { continue };
        if c < p {
            return None;
        }
        max_delta = max_delta.max(c - p);
        valid_pairs += 1;
    }
    (valid_pairs > 0).then(|| ((max_delta as f64 / wall_100ns as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

fn thread_cpu_pct(prev: Option<ThreadCpuSample>, curr: Option<ThreadCpuSample>, wall_100ns: u64) -> Option<f32> {
    let (p, c) = (prev?, curr?);
    if p.tid == 0 || p.tid != c.tid || p.created_100ns != c.created_100ns || c.cpu_100ns < p.cpu_100ns {
        return None;
    }
    let delta = c.cpu_100ns - p.cpu_100ns;
    Some(((delta as f64 / wall_100ns as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

/// Fixed-size percentage histogram (`0..=100%`, ~424 bytes, zero allocations).
#[derive(Clone, Debug)]
pub struct PctHist {
    buckets: [u32; 101],
    count: u64,
    sum: f64,
    max: f32,
}

impl Default for PctHist {
    fn default() -> Self {
        Self::new()
    }
}

impl PctHist {
    pub const fn new() -> Self {
        Self { buckets: [0; 101], count: 0, sum: 0.0, max: 0.0 }
    }

    pub fn record(&mut self, pct: f32) {
        if !pct.is_finite() {
            return;
        }
        let clamped = pct.clamp(0.0, 100.0);
        let idx = (clamped.round() as usize).min(100);
        self.buckets[idx] = self.buckets[idx].saturating_add(1);
        self.count += 1;
        self.sum += f64::from(clamped);
        if clamped > self.max {
            self.max = clamped;
        }
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn avg(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }

    pub fn max(&self) -> f32 {
        self.max
    }

    pub fn percentile(&self, pct: u32) -> u8 {
        if self.count == 0 {
            return 0;
        }
        let pct = pct.min(100);
        let target = (self.count * u64::from(pct)).div_ceil(100).max(1);
        let mut seen = 0u64;
        for (bucket, &n) in self.buckets.iter().enumerate() {
            seen += u64::from(n);
            if seen >= target {
                return bucket as u8;
            }
        }
        100
    }
}

/// Constant-memory scalar accumulator (`avg / min / max / last`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ScalarStats {
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
    last: f64,
}

impl ScalarStats {
    pub const fn new() -> Self {
        Self { count: 0, sum: 0.0, min: 0.0, max: 0.0, last: 0.0 }
    }

    pub fn record(&mut self, value: f64) {
        if !value.is_finite() {
            return;
        }
        if self.count == 0 {
            self.min = value;
            self.max = value;
        } else {
            if value < self.min {
                self.min = value;
            }
            if value > self.max {
                self.max = value;
            }
        }
        self.count += 1;
        self.sum += value;
        self.last = value;
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn avg(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }

    pub fn min(&self) -> f64 {
        self.min
    }

    pub fn max(&self) -> f64 {
        self.max
    }

    pub fn last(&self) -> f64 {
        self.last
    }
}

/// Fixed-memory accumulator used for both the rolling 60-second `core.log`
/// window and the full-run `report.txt` summary.
#[derive(Clone, Debug, Default)]
pub struct LoadAccumulator {
    samples: u64,
    elapsed_secs: f64,
    sys_cpu: PctHist,
    proc_cpu: PctHist,
    proc_cores: ScalarStats,
    main_cpu: PctHist,
    sim_cpu: PctHist,
    gpu_sys: PctHist,
    gpu_proc: PctHist,
    vram_mib: ScalarStats,
    vram_budget_mib: ScalarStats,
    sys_mem_pct: PctHist,
    sys_avail_gib: ScalarStats,
    proc_ws_mib: ScalarStats,
    proc_priv_mib: ScalarStats,
    fw_heap_mib: ScalarStats,
}

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

impl LoadAccumulator {
    pub const fn new() -> Self {
        Self {
            samples: 0,
            elapsed_secs: 0.0,
            sys_cpu: PctHist::new(),
            proc_cpu: PctHist::new(),
            proc_cores: ScalarStats::new(),
            main_cpu: PctHist::new(),
            sim_cpu: PctHist::new(),
            gpu_sys: PctHist::new(),
            gpu_proc: PctHist::new(),
            vram_mib: ScalarStats::new(),
            vram_budget_mib: ScalarStats::new(),
            sys_mem_pct: PctHist::new(),
            sys_avail_gib: ScalarStats::new(),
            proc_ws_mib: ScalarStats::new(),
            proc_priv_mib: ScalarStats::new(),
            fw_heap_mib: ScalarStats::new(),
        }
    }

    pub fn record(&mut self, sample: &LoadSample, elapsed: Duration) {
        self.samples += 1;
        self.elapsed_secs += elapsed.as_secs_f64();
        if let Some(sys) = sample.sys_cpu_pct {
            self.sys_cpu.record(sys);
        }
        if let Some(proc_pct) = sample.proc_cpu_pct {
            self.proc_cpu.record(proc_pct);
        }
        if let Some(cores) = sample.proc_cpu_cores {
            self.proc_cores.record(f64::from(cores));
        }
        if let Some(m) = sample.main_cpu_pct {
            self.main_cpu.record(m);
        }
        if let Some(s) = sample.sim_cpu_pct {
            self.sim_cpu.record(s);
        }
        if let Some(g) = sample.gpu_sys_pct {
            self.gpu_sys.record(g);
        }
        if let Some(gp) = sample.gpu_proc_pct {
            self.gpu_proc.record(gp);
        }
        if let Some(v) = sample.vram_usage_bytes {
            self.vram_mib.record(v as f64 / MIB);
        }
        if let Some(b) = sample.vram_budget_bytes {
            self.vram_budget_mib.record(b as f64 / MIB);
        }
        self.sys_mem_pct.record(f32::from(sample.sys_mem_load_pct));
        self.sys_avail_gib.record(sample.sys_mem_avail_bytes as f64 / GIB);
        self.proc_ws_mib.record(sample.proc_working_set_bytes as f64 / MIB);
        self.proc_priv_mib.record(sample.proc_private_bytes as f64 / MIB);
        self.fw_heap_mib.record(sample.framework_heap_bytes as f64 / MIB);
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Formats one concise `core.log` line for a completed window.
    pub fn format_window_line(&self) -> Option<String> {
        if self.samples == 0 {
            return None;
        }
        let mut cpu_parts = Vec::new();
        if self.sys_cpu.count() > 0 {
            cpu_parts.push(format!("sys {:.0}% (max {:.0}%)", self.sys_cpu.avg(), self.sys_cpu.max()));
        }
        if self.proc_cpu.count() > 0 {
            cpu_parts.push(format!("proc {:.0}% / {:.1}c (max {:.1}c)", self.proc_cpu.avg(), self.proc_cores.avg(), self.proc_cores.max()));
        }
        if self.main_cpu.count() > 0 {
            cpu_parts.push(format!("main {:.0}% (max {:.0}%)", self.main_cpu.avg(), self.main_cpu.max()));
        }
        if self.sim_cpu.count() > 0 {
            cpu_parts.push(format!("sim {:.0}% (max {:.0}%)", self.sim_cpu.avg(), self.sim_cpu.max()));
        }
        let cpu_seg = if cpu_parts.is_empty() { String::new() } else { format!("cpu {}; ", cpu_parts.join(" ")) };

        let mut gpu_parts = Vec::new();
        if self.gpu_sys.count() > 0 {
            gpu_parts.push(format!("sys {:.0}% (max {:.0}%)", self.gpu_sys.avg(), self.gpu_sys.max()));
        }
        if self.gpu_proc.count() > 0 {
            gpu_parts.push(format!("proc {:.0}% (max {:.0}%)", self.gpu_proc.avg(), self.gpu_proc.max()));
        }
        if self.vram_mib.count() > 0 {
            if self.vram_budget_mib.count() > 0 && self.vram_budget_mib.last() > 0.0 {
                gpu_parts.push(format!("vram {:.0}/{:.0} MiB (max {:.0})", self.vram_mib.last(), self.vram_budget_mib.last(), self.vram_mib.max()));
            } else {
                gpu_parts.push(format!("vram {:.0} MiB (max {:.0})", self.vram_mib.last(), self.vram_mib.max()));
            }
        }
        let gpu_seg = if gpu_parts.is_empty() { String::new() } else { format!("gpu {}; ", gpu_parts.join(" ")) };

        let mem = format!(
            "mem sys {:.0}% ({:.1} GiB avail) proc ws {:.0} MiB priv {:.0} MiB (max {:.0} MiB) fw {:.1} MiB",
            self.sys_mem_pct.avg(),
            self.sys_avail_gib.last(),
            self.proc_ws_mib.last(),
            self.proc_priv_mib.last(),
            self.proc_priv_mib.max(),
            self.fw_heap_mib.last(),
        );

        Some(format!("system load ({:.0}s, {} samples): {cpu_seg}{gpu_seg}{mem}", self.elapsed_secs, self.samples))
    }

    /// Formats multi-line run summary for `report.txt`.
    pub fn format_report_lines(&self) -> Vec<String> {
        if self.samples == 0 {
            return Vec::new();
        }
        let mut lines = Vec::new();
        if self.sys_cpu.count() > 0 {
            lines.push(format!(
                "Samples: {} over {} (system CPU avg {:.0}% / p95 {}% / max {:.0}%)",
                self.samples,
                format_duration(self.elapsed_secs),
                self.sys_cpu.avg(),
                self.sys_cpu.percentile(95),
                self.sys_cpu.max(),
            ));
        } else {
            lines.push(format!("Samples: {} over {}", self.samples, format_duration(self.elapsed_secs)));
        }
        if self.proc_cpu.count() > 0 {
            lines.push(format!(
                "EU4 CPU: avg {:.0}% ({:.2} cores) / p95 {}% / max {:.0}% ({:.2} cores)",
                self.proc_cpu.avg(),
                self.proc_cores.avg(),
                self.proc_cpu.percentile(95),
                self.proc_cpu.max(),
                self.proc_cores.max(),
            ));
        }
        if self.main_cpu.count() > 0 || self.sim_cpu.count() > 0 {
            let mut parts = Vec::new();
            if self.main_cpu.count() > 0 {
                parts.push(format!("main avg {:.0}% / p95 {}% / max {:.0}%", self.main_cpu.avg(), self.main_cpu.percentile(95), self.main_cpu.max()));
            }
            if self.sim_cpu.count() > 0 {
                parts.push(format!("sim avg {:.0}% / p95 {}% / max {:.0}%", self.sim_cpu.avg(), self.sim_cpu.percentile(95), self.sim_cpu.max()));
            }
            lines.push(format!("Thread CPU (single-core %): {}", parts.join("; ")));
        }
        if self.gpu_sys.count() > 0 || self.gpu_proc.count() > 0 || self.vram_mib.count() > 0 {
            let mut parts = Vec::new();
            if self.gpu_sys.count() > 0 {
                parts.push(format!("system avg {:.0}% / p95 {}% / max {:.0}%", self.gpu_sys.avg(), self.gpu_sys.percentile(95), self.gpu_sys.max()));
            }
            if self.gpu_proc.count() > 0 {
                parts.push(format!("EU4 avg {:.0}% / p95 {}% / max {:.0}%", self.gpu_proc.avg(), self.gpu_proc.percentile(95), self.gpu_proc.max()));
            }
            if self.vram_mib.count() > 0 {
                if self.vram_budget_mib.count() > 0 && self.vram_budget_mib.last() > 0.0 {
                    parts.push(format!(
                        "VRAM avg {:.0} / max {:.0} MiB (budget {:.0} MiB)",
                        self.vram_mib.avg(),
                        self.vram_mib.max(),
                        self.vram_budget_mib.last()
                    ));
                } else {
                    parts.push(format!("VRAM avg {:.0} / max {:.0} MiB", self.vram_mib.avg(), self.vram_mib.max()));
                }
            }
            lines.push(format!("GPU: {}", parts.join("; ")));
        }
        lines.push(format!(
            "Memory: system avg {:.0}% / max {:.0}% (min {:.1} GiB avail); EU4 ws avg {:.0} / max {:.0} MiB, private avg {:.0} / max {:.0} MiB; framework heap max {:.1} MiB",
            self.sys_mem_pct.avg(),
            self.sys_mem_pct.max(),
            self.sys_avail_gib.min(),
            self.proc_ws_mib.avg(),
            self.proc_ws_mib.max(),
            self.proc_priv_mib.avg(),
            self.proc_priv_mib.max(),
            self.fw_heap_mib.max(),
        ));
        lines
    }
}

fn format_duration(secs: f64) -> String {
    let total = secs.round() as u64;
    if total >= 3600 {
        format!("{}h {}m", total / 3600, (total % 3600) / 60)
    } else if total >= 60 {
        format!("{}m {}s", total / 60, total % 60)
    } else {
        format!("{total}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::gpu::{AdapterLuid, GpuNodeTimes};

    fn nodes_ms(luid: AdapterLuid, nodes: &[(Option<u64>, Option<u64>)]) -> GpuNodeSnapshot {
        let to_100ns = |ms: u64| ms * 10_000;
        GpuNodeSnapshot { luid, nodes: nodes.iter().map(|&(g, p)| GpuNodeTimes { global_100ns: g.map(to_100ns), process_100ns: p.map(to_100ns) }).collect() }
    }

    fn sample_raw(
        sys_idle_ms: u64,
        sys_kernel_ms: u64,
        sys_user_ms: u64,
        proc_ms: u64,
        main: Option<ThreadCpuSample>,
        sim: Option<ThreadCpuSample>,
        gpu_nodes: Option<GpuNodeSnapshot>,
    ) -> RawSample {
        let to_100ns = |ms: u64| ms * 10_000;
        RawSample {
            cpu: CpuSnapshot {
                system: Some(SystemCpuTimes { idle_100ns: to_100ns(sys_idle_ms), kernel_100ns: to_100ns(sys_kernel_ms), user_100ns: to_100ns(sys_user_ms) }),
                process: Some(ProcessCpuTimes { kernel_100ns: to_100ns(proc_ms / 2), user_100ns: to_100ns(proc_ms - proc_ms / 2) }),
                main_thread: main,
                sim_thread: sim,
                logical_cores: 8,
            },
            memory: MemorySnapshot {
                sys_load_pct: 62,
                sys_avail_bytes: 12 * 1024 * 1024 * 1024,
                proc_working_set_bytes: 2500 * 1024 * 1024,
                proc_private_bytes: 2200 * 1024 * 1024,
                framework_heap_bytes: 24 * 1024 * 1024,
            },
            gpu_mem: Some(GpuMemorySample { local_usage_bytes: 1200 * 1024 * 1024, local_budget_bytes: 10240 * 1024 * 1024 }),
            gpu_nodes,
        }
    }

    fn thread_ms(tid: u32, created: u64, ms: u64) -> ThreadCpuSample {
        ThreadCpuSample { tid, created_100ns: created, cpu_100ns: ms * 10_000 }
    }

    #[test]
    fn compute_sample_calculates_cpu_threads_and_max_engine_gpu_utilization() {
        let luid = AdapterLuid { low: 7, high: 0 };
        let prev = sample_raw(
            1000,
            1000,
            0,
            500,
            Some(thread_ms(10, 1, 100)),
            Some(thread_ms(20, 2, 200)),
            Some(nodes_ms(luid, &[(Some(100), Some(50)), (Some(200), Some(25))])),
        );
        let curr = sample_raw(
            31_000,
            35_000,
            6_000,
            10_500,
            Some(thread_ms(10, 1, 3_100)),
            Some(thread_ms(20, 2, 4_700)),
            Some(nodes_ms(luid, &[(Some(2_100), Some(1_550)), (Some(700), Some(275))])),
        );

        let s = compute_sample(&prev, &curr, Duration::from_secs(5)).expect("valid 5s sample");
        assert!((s.sys_cpu_pct.unwrap() - 25.0).abs() < 0.05);
        assert!((s.proc_cpu_cores.unwrap() - 2.0).abs() < 0.01);
        assert!((s.proc_cpu_pct.unwrap() - 25.0).abs() < 0.05);
        assert!((s.main_cpu_pct.unwrap() - 60.0).abs() < 0.05);
        assert!((s.sim_cpu_pct.unwrap() - 90.0).abs() < 0.05);
        assert!((s.gpu_sys_pct.unwrap() - 40.0).abs() < 0.05);
        assert!((s.gpu_proc_pct.unwrap() - 30.0).abs() < 0.05);
    }

    #[test]
    fn compute_sample_rejects_sleep_gaps_tid_reuse_tdr_and_failed_node_queries() {
        let luid_a = AdapterLuid { low: 1, high: 0 };
        let luid_b = AdapterLuid { low: 2, high: 0 };
        let prev =
            sample_raw(0, 0, 0, 0, Some(thread_ms(10, 100, 0)), Some(thread_ms(20, 200, 0)), Some(nodes_ms(luid_a, &[(Some(1000), None), (None, Some(500))])));
        let curr = sample_raw(
            1000,
            2000,
            0,
            1000,
            Some(thread_ms(10, 100, 500)),
            Some(thread_ms(20, 999, 500)), // same TID reused with new creation time
            Some(nodes_ms(luid_b, &[(Some(1500), Some(500)), (Some(500), Some(500))])),
        );

        assert!(compute_sample(&prev, &curr, Duration::from_secs(60)).is_none(), "sleep gap skipped");
        assert!(compute_sample(&prev, &curr, Duration::from_nanos(50)).is_none(), "sub-100ns gap skipped");
        assert!(compute_sample(&prev, &curr, MAX_DELTA_GAP).is_some(), "exact MAX_DELTA_GAP allowed");

        let s = compute_sample(&prev, &curr, Duration::from_secs(5)).unwrap();
        assert!(s.main_cpu_pct.is_some());
        assert!(s.sim_cpu_pct.is_none(), "reused TID with different creation time skips delta");
        assert!(s.gpu_sys_pct.is_none(), "switched adapter LUID skips first delta");
        assert!(s.gpu_proc_pct.is_none());

        // Transient failure recovery (None -> Some) does not synthesize a 100% spike,
        // and TDR counter reset (curr < prev) drops that channel cleanly.
        let tdr_prev = sample_raw(0, 0, 0, 0, None, None, Some(nodes_ms(luid_a, &[(Some(5000), None), (None, Some(1000))])));
        let tdr_curr = sample_raw(1000, 2000, 0, 500, None, None, Some(nodes_ms(luid_a, &[(Some(100), Some(999_999)), (Some(999_999), Some(1500))])));
        let tdr = compute_sample(&tdr_prev, &tdr_curr, Duration::from_secs(5)).unwrap();
        assert!(tdr.gpu_sys_pct.is_none(), "counter decrease (TDR) yields None");
        assert!((tdr.gpu_proc_pct.unwrap() - 10.0).abs() < 0.05, "node 0 None->Some ignored, node 1 valid 500ms/5s = 10%");
    }

    #[test]
    fn histograms_and_scalars_ignore_non_finite_values_and_handle_empty() {
        let mut h = PctHist::new();
        assert_eq!(h.avg(), 0.0);
        assert_eq!(h.percentile(95), 0);
        h.record(f32::NAN);
        h.record(f32::INFINITY);
        assert_eq!(h.count(), 0);
        h.record(-5.0);
        h.record(150.0);
        assert_eq!(h.count(), 2);
        assert_eq!(h.percentile(0), 0);
        assert_eq!(h.percentile(100), 100);
        assert_eq!(h.percentile(200), 100);

        let mut s = ScalarStats::new();
        s.record(f64::NAN);
        s.record(f64::NEG_INFINITY);
        assert_eq!(s.count(), 0);
        s.record(42.0);
        assert_eq!((s.min(), s.max(), s.avg(), s.last()), (42.0, 42.0, 42.0, 42.0));
    }

    #[test]
    fn accumulator_handles_full_and_gpu_less_vm_samples_and_formats_durations() {
        assert_eq!(format_duration(45.0), "45s");
        assert_eq!(format_duration(125.0), "2m 5s");
        assert_eq!(format_duration(3725.0), "1h 2m");

        let mut vm_acc = LoadAccumulator::new();
        let vm_sample = LoadSample {
            sys_cpu_pct: Some(20.0),
            proc_cpu_pct: Some(10.0),
            proc_cpu_cores: Some(0.8),
            main_cpu_pct: None,
            sim_cpu_pct: None,
            gpu_sys_pct: None,
            gpu_proc_pct: None,
            vram_usage_bytes: None,
            vram_budget_bytes: None,
            sys_mem_load_pct: 50,
            sys_mem_avail_bytes: 8 * 1024 * 1024 * 1024,
            proc_working_set_bytes: 1000 * 1024 * 1024,
            proc_private_bytes: 900 * 1024 * 1024,
            framework_heap_bytes: 10 * 1024 * 1024,
        };
        vm_acc.record(&vm_sample, Duration::from_secs(5));
        let vm_line = vm_acc.format_window_line().unwrap();
        assert!(!vm_line.contains("gpu "), "omits gpu section when unavailable: {vm_line}");
        assert_eq!(vm_acc.format_report_lines().len(), 3);

        let mut acc = LoadAccumulator::new();
        for i in 1..=20 {
            let sample = LoadSample {
                sys_cpu_pct: Some((i * 4) as f32),
                proc_cpu_pct: Some((i * 2) as f32),
                proc_cpu_cores: Some(i as f32 * 0.16),
                main_cpu_pct: Some(50.0 + i as f32),
                sim_cpu_pct: Some(70.0 + i as f32),
                gpu_sys_pct: Some(30.0 + i as f32),
                gpu_proc_pct: Some(20.0 + i as f32),
                vram_usage_bytes: Some((1000 + i * 10) * 1024 * 1024),
                vram_budget_bytes: Some(0),
                sys_mem_load_pct: 65,
                sys_mem_avail_bytes: 10 * 1024 * 1024 * 1024,
                proc_working_set_bytes: 2400 * 1024 * 1024,
                proc_private_bytes: 2100 * 1024 * 1024,
                framework_heap_bytes: 16 * 1024 * 1024,
            };
            acc.record(&sample, Duration::from_secs(5));
        }

        let line = acc.format_window_line().unwrap();
        assert!(line.contains("system load (100s, 20 samples):"));
        assert!(line.contains("vram 1200 MiB (max 1200)"), "zero budget omits denominator: {line}");
        let report = acc.format_report_lines();
        assert_eq!(report.len(), 5);
        assert!(report[0].contains("p95 76%"));
    }
}

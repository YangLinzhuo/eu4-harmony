//! Coordinated shutdown cleanup and phase timing across `eu4.exe`'s teardown.
//!
//! After `CApplication::Run` (`0x14c2d00`) returns, `eu4.exe`'s `main`
//! (`0x8757e0`) clears the active idler (`0x20f9d0`), nulls its
//! `unique_ptr<CEU4Application>` (`[rsp+0x60] = 0` at `0x87823d`, deliberately
//! skipping `CEU4Application::~CEU4Application` / `GfxReleaseDevice` /
//! `CApplication::~CApplication` on normal exit), and then tears down the
//! remaining runtime subsystems in order:
//!
//! 1. `EOS_Shutdown` wrapper (`0x169a270`);
//! 2. `CContextOwner::~CContextOwner` (`0x1565270`, `SDL_CloseAudioDevice` and
//!    `POPS_Shutdown`);
//! 3. `SteamAPI_Shutdown()`, token table teardown (`0x170d910`), and
//!    `PHYSFS_deinit` wrapper (`0x1714a60`).
//!
//! Observing these three milestones ensures:
//! - `drawing::stop()` ensures the simulation thread has exited even if
//!   `CApplication::Run` returned outside `app_frame_after`;
//! - every Direct3D 9 COM object held by Harmony (`framework_ui`, `screenshot`
//!   including its cached system-memory staging surface, `flag_atlas`, and any
//!   remaining `text::unicode` pages) is released on the main thread right
//!   before `EOS_Shutdown` instead of being left alive into `ExitProcess`
//!   (avoiding D3D9 / Steam Overlay teardown under the Windows loader lock);
//! - `window_input`'s subclass switches to passthrough (and restores
//!   `GWLP_WNDPROC` when topmost) before `SDL_DestroyWindow` (on restart) and
//!   before `EOS_Shutdown` / `ExitProcess` (on normal exit);
//! - background threads (`music` PhysFS reads, `ui-tex` preload workers,
//!   `eu4-harmony saves` compression, `harmony-trigger-free`, and
//!   `harmony-dir-watch`) drain cleanly before `PHYSFS_deinit` and
//!   `ExitProcess`;
//! - each teardown stage's wall time is logged to `core.log` so future shutdown
//!   stalls pinpoint the exact phase immediately.
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::Point;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `eu4.exe`'s `EOS_Shutdown` wrapper (`0x169a270`, 0 args).
const EOS_SHUTDOWN: usize = 0x169a270;
/// `CContextOwner::~CContextOwner` (`0x1565270`, 1 arg: context owner), which
/// closes SDL audio and runs `POPS_Shutdown`.
const CONTEXT_OWNER_DESTROY: usize = 0x1565270;
/// `PHYSFS_deinit` wrapper (`0x1714a60`, 0 args), called after
/// `SteamAPI_Shutdown` and token teardown.
const PHYSFS_DEINIT: usize = 0x1714a60;

/// Maximum time shutdown waits for an in-flight screenshot pixel copyout
/// before leaving the locked surface intact.
const SCREENSHOT_DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// Maximum time shutdown waits for in-flight music PhysFS reads before
/// `PHYSFS_deinit`.
const SOUND_DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// Maximum time shutdown waits for in-flight UI texture preload workers before
/// `PHYSFS_deinit`.
const UI_TEXTURE_DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// Maximum time shutdown waits for an in-flight background save compression
/// (such as an ironman exit save) before `ExitProcess`.
const SAVE_DRAIN_LIMIT: Duration = Duration::from_secs(15);
/// Maximum time shutdown waits for the background hardware/load telemetry
/// sampler thread to flush its final window and exit.
const TELEMETRY_DRAIN_LIMIT: Duration = Duration::from_millis(500);

#[derive(Default)]
struct PhaseClock {
    shutdown_started: Option<Instant>,
    eos_started: Option<Instant>,
    context_started: Option<Instant>,
    context_finished: Option<Instant>,
    physfs_started: Option<Instant>,
}

impl PhaseClock {
    fn mark_started(&mut self, now: Instant) {
        self.shutdown_started.get_or_insert(now);
    }

    fn begin_eos(&mut self, now: Instant) {
        self.mark_started(now);
        self.eos_started = Some(now);
    }

    fn finish_eos(&mut self, now: Instant) -> Option<Duration> {
        self.eos_started.take().map(|t| now.saturating_duration_since(t))
    }

    fn begin_context(&mut self, now: Instant) {
        self.mark_started(now);
        self.context_started = Some(now);
    }

    fn finish_context(&mut self, now: Instant) -> Option<Duration> {
        self.context_finished = Some(now);
        self.context_started.take().map(|t| now.saturating_duration_since(t))
    }

    fn take_steam_gap(&mut self, now: Instant) -> Option<Duration> {
        self.mark_started(now);
        self.context_finished.take().map(|t| now.saturating_duration_since(t))
    }

    fn begin_physfs(&mut self, now: Instant) {
        self.mark_started(now);
        self.physfs_started = Some(now);
    }

    fn finish_physfs(&mut self, now: Instant) -> (Option<Duration>, Option<Duration>) {
        let physfs = self.physfs_started.take().map(|t| now.saturating_duration_since(t));
        let total = self.shutdown_started.map(|t| now.saturating_duration_since(t));
        (physfs, total)
    }
}

/// Releases framework D3D9 overlay and cache resources shared between
/// `before_reset` (device loss/reset) and shutdown teardown.
pub(crate) fn release_d3d9_overlays_and_caches() {
    eu4_harmony_core_framework_ui::device_reset();
    eu4_harmony_core_render::hd_textures::on_device_reset();
    eu4_harmony_core_speed::on_device_reset();
    eu4_harmony_core_text::unicode::on_device_reset();
}

/// Private internal seam isolating live subsystem teardown operations and
/// logging underneath [`ShutdownCoordinator`].
trait ShutdownTargets {
    fn now(&self) -> Instant;
    fn stop_simulation(&mut self);
    fn begin_sound_shutdown(&mut self);
    fn begin_speed_shutdown(&mut self);
    fn begin_telemetry_shutdown(&mut self);
    fn release_d3d9_overlays_and_caches(&mut self);
    fn shutdown_screenshot(&mut self, limit: Duration) -> bool;
    fn clear_d3d9_device(&mut self);
    fn release_unicode_d3d9(&mut self) -> usize;
    fn detach_window_input(&mut self);
    fn drain_sound(&mut self, limit: Duration) -> bool;
    fn drain_speed_shutdown(&mut self, limits: eu4_harmony_core_speed::DrainLimits) -> eu4_harmony_core_speed::DrainReport;
    fn drain_telemetry(&mut self, limit: Duration) -> bool;
    fn write_report(&mut self);
    fn checkpoint_logs(&mut self);
    fn record_log(&mut self, line: String);
}

struct LiveTargets;

impl ShutdownTargets for LiveTargets {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn stop_simulation(&mut self) {
        eu4_harmony_core_render::drawing::stop();
    }
    fn begin_sound_shutdown(&mut self) {
        eu4_harmony_core_tweaks::sound::begin_shutdown();
    }
    fn begin_speed_shutdown(&mut self) {
        super::perf_bridge::shutdown(true);
        eu4_harmony_core_speed::begin_shutdown();
    }
    fn begin_telemetry_shutdown(&mut self) {
        eu4_harmony_core_base::telemetry::begin_shutdown();
    }
    fn release_d3d9_overlays_and_caches(&mut self) {
        release_d3d9_overlays_and_caches();
    }
    fn shutdown_screenshot(&mut self, limit: Duration) -> bool {
        eu4_harmony_core_render::screenshot::shutdown(limit)
    }
    fn clear_d3d9_device(&mut self) {
        eu4_harmony_core_render::hd_textures::log_shutdown_stats();
        eu4_harmony_core_interface::responsive_ui::log_shutdown_stats();
        eu4_harmony_core_render::d3d9::clear_device();
    }
    fn release_unicode_d3d9(&mut self) -> usize {
        eu4_harmony_core_text::unicode::release_d3d9()
    }
    fn detach_window_input(&mut self) {
        let _ = eu4_harmony_core_render::window_input::detach();
    }
    fn drain_sound(&mut self, limit: Duration) -> bool {
        eu4_harmony_core_tweaks::sound::shutdown(limit)
    }
    fn drain_speed_shutdown(&mut self, limits: eu4_harmony_core_speed::DrainLimits) -> eu4_harmony_core_speed::DrainReport {
        eu4_harmony_core_speed::drain_shutdown(limits)
    }
    fn drain_telemetry(&mut self, limit: Duration) -> bool {
        eu4_harmony_core_base::telemetry::shutdown(limit)
    }
    fn write_report(&mut self) {
        eu4_harmony_core_base::report::write();
    }
    fn checkpoint_logs(&mut self) {
        eu4_harmony_core_base::log::checkpoint_for_shutdown();
    }
    fn record_log(&mut self, line: String) {
        log!("{line}");
    }
}

/// Coordinates the three-milestone shutdown sequence (`EOS_Shutdown`,
/// `CContextOwner::~CContextOwner`, `PHYSFS_deinit`) and its phase timings.
#[derive(Default)]
struct ShutdownCoordinator {
    clock: PhaseClock,
}

impl ShutdownCoordinator {
    const fn new() -> Self {
        Self { clock: PhaseClock { shutdown_started: None, eos_started: None, context_started: None, context_finished: None, physfs_started: None } }
    }

    fn on_eos_before(&mut self, targets: &mut impl ShutdownTargets) {
        let cleanup_started = targets.now();
        self.clock.mark_started(cleanup_started);

        targets.stop_simulation();
        targets.begin_sound_shutdown();
        targets.begin_speed_shutdown();
        targets.begin_telemetry_shutdown();

        targets.release_d3d9_overlays_and_caches();
        if !targets.shutdown_screenshot(SCREENSHOT_DRAIN_LIMIT) {
            targets.record_log(format!(
                "shutdown: in-flight screenshot copyout did not finish within {:.0} ms; leaving locked surface intact",
                ms(SCREENSHOT_DRAIN_LIMIT)
            ));
        }
        targets.clear_d3d9_device();
        let leftover_pages = targets.release_unicode_d3d9();
        targets.detach_window_input();

        let elapsed = targets.now().saturating_duration_since(cleanup_started);
        if leftover_pages > 0 {
            targets.record_log(format!("shutdown: released framework D3D9 resources and {leftover_pages} font page(s) in {:.1} ms", ms(elapsed)));
        } else {
            targets.record_log(format!("shutdown: released framework D3D9 resources in {:.1} ms", ms(elapsed)));
        }

        self.clock.begin_eos(targets.now());
    }

    fn on_eos_after(&mut self, targets: &mut impl ShutdownTargets) {
        if let Some(d) = self.clock.finish_eos(targets.now()) {
            targets.record_log(format!("shutdown: EOS_Shutdown finished in {:.1} ms", ms(d)));
        }
    }

    fn on_context_owner_before(&mut self, targets: &mut impl ShutdownTargets) {
        self.clock.begin_context(targets.now());
        targets.begin_sound_shutdown();
    }

    fn on_context_owner_after(&mut self, targets: &mut impl ShutdownTargets) {
        if let Some(d) = self.clock.finish_context(targets.now()) {
            targets.record_log(format!("shutdown: CContextOwner::~CContextOwner (audio + POPS) finished in {:.1} ms", ms(d)));
        }
    }

    fn on_physfs_deinit_before(&mut self, targets: &mut impl ShutdownTargets) {
        let now = targets.now();
        if let Some(d) = self.clock.take_steam_gap(now) {
            targets.record_log(format!("shutdown: SteamAPI_Shutdown + token teardown finished in {:.1} ms", ms(d)));
        }
        let drain_started = targets.now();
        if !targets.drain_sound(SOUND_DRAIN_LIMIT) {
            targets.record_log(format!("shutdown: music PhysFS analysis did not finish within {:.0} ms; continuing to PHYSFS_deinit", ms(SOUND_DRAIN_LIMIT)));
        }
        let speed_report =
            targets.drain_speed_shutdown(eu4_harmony_core_speed::DrainLimits { ui_textures: UI_TEXTURE_DRAIN_LIMIT, background_saves: SAVE_DRAIN_LIMIT });
        if !speed_report.ui_textures_drained {
            targets.record_log(format!("shutdown: UI texture preload did not finish within {:.0} ms; continuing to PHYSFS_deinit", ms(UI_TEXTURE_DRAIN_LIMIT)));
        }
        if !speed_report.background_saves_drained {
            targets
                .record_log(format!("shutdown: background save compression did not finish within {:.0} ms; continuing to PHYSFS_deinit", ms(SAVE_DRAIN_LIMIT)));
        }
        if !targets.drain_telemetry(TELEMETRY_DRAIN_LIMIT) {
            targets.record_log(format!("shutdown: telemetry sampler did not finish within {:.0} ms; continuing to PHYSFS_deinit", ms(TELEMETRY_DRAIN_LIMIT)));
        }
        targets.write_report();
        let watchers_stopped = speed_report.watchers_stopped;
        let elapsed = targets.now().saturating_duration_since(drain_started);
        targets
            .record_log(format!("shutdown: drained framework background threads in {:.1} ms ({watchers_stopped} directory watcher(s) stopped)", ms(elapsed)));
        self.clock.begin_physfs(targets.now());
    }

    fn on_physfs_deinit_after(&mut self, targets: &mut impl ShutdownTargets) {
        let (physfs, total) = self.clock.finish_physfs(targets.now());
        match (physfs, total) {
            (Some(p), Some(t)) => targets.record_log(format!("shutdown: PHYSFS_deinit finished in {:.1} ms (total shutdown {:.1} ms)", ms(p), ms(t))),
            (Some(p), None) => targets.record_log(format!("shutdown: PHYSFS_deinit finished in {:.1} ms", ms(p))),
            _ => {}
        }
        targets.checkpoint_logs();
    }
}

static COORDINATOR: Mutex<ShutdownCoordinator> = Mutex::new(ShutdownCoordinator::new());

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn eos_before(_: &mut Call) {
    eu4_harmony_core_base::guarded("shutdown: eos before", || {
        COORDINATOR.lock().unwrap_or_else(|e| e.into_inner()).on_eos_before(&mut LiveTargets);
    });
}

fn eos_after(_: &mut Call) {
    eu4_harmony_core_base::guarded("shutdown: eos after", || {
        COORDINATOR.lock().unwrap_or_else(|e| e.into_inner()).on_eos_after(&mut LiveTargets);
    });
}

fn context_owner_before(_: &mut Call) {
    eu4_harmony_core_base::guarded("shutdown: context owner before", || {
        COORDINATOR.lock().unwrap_or_else(|e| e.into_inner()).on_context_owner_before(&mut LiveTargets);
    });
}

fn context_owner_after(_: &mut Call) {
    eu4_harmony_core_base::guarded("shutdown: context owner after", || {
        COORDINATOR.lock().unwrap_or_else(|e| e.into_inner()).on_context_owner_after(&mut LiveTargets);
    });
}

fn physfs_deinit_before(_: &mut Call) {
    eu4_harmony_core_base::guarded("shutdown: drain background work before PHYSFS_deinit", || {
        COORDINATOR.lock().unwrap_or_else(|e| e.into_inner()).on_physfs_deinit_before(&mut LiveTargets);
    });
}

fn physfs_deinit_after(_: &mut Call) {
    eu4_harmony_core_base::guarded("shutdown: physfs deinit after", || {
        COORDINATOR.lock().unwrap_or_else(|e| e.into_inner()).on_physfs_deinit_after(&mut LiveTargets);
    });
}

pub(crate) fn points() -> Vec<Point> {
    vec![
        Point::observe(EOS_SHUTDOWN, "40 53 48 83 ec 20 48 8b 0d 2b 9c d9 00 48 85 c9", "EOS shutdown", 0, Some(eos_before), Some(eos_after)),
        Point::observe(
            CONTEXT_OWNER_DESTROY,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57",
            "context owner destructor",
            1,
            Some(context_owner_before),
            Some(context_owner_after),
        ),
        Point::observe(
            PHYSFS_DEINIT,
            "48 83 ec 28 48 8b 0d cd 30 c4 00 48 85 c9 74 10",
            "PhysFS deinit",
            0,
            Some(physfs_deinit_before),
            Some(physfs_deinit_after),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockTargets {
        clock: Instant,
        screenshot_drained: bool,
        sound_drained: bool,
        ui_textures_drained: bool,
        saves_drained: bool,
        telemetry_drained: bool,
        leftover_pages: usize,
        watchers_stopped: usize,
        events: Vec<&'static str>,
        logs: Vec<String>,
    }

    impl MockTargets {
        fn new(clock: Instant) -> Self {
            Self {
                clock,
                screenshot_drained: true,
                sound_drained: true,
                ui_textures_drained: true,
                saves_drained: true,
                telemetry_drained: true,
                leftover_pages: 0,
                watchers_stopped: 2,
                events: Vec::new(),
                logs: Vec::new(),
            }
        }

        fn advance(&mut self, ms: u64) {
            self.clock += Duration::from_millis(ms);
        }
    }

    impl ShutdownTargets for MockTargets {
        fn now(&self) -> Instant {
            self.clock
        }
        fn stop_simulation(&mut self) {
            self.events.push("stop_simulation");
        }
        fn begin_sound_shutdown(&mut self) {
            self.events.push("begin_sound_shutdown");
        }
        fn begin_speed_shutdown(&mut self) {
            self.events.push("begin_speed_shutdown");
        }
        fn begin_telemetry_shutdown(&mut self) {
            self.events.push("begin_telemetry_shutdown");
        }
        fn release_d3d9_overlays_and_caches(&mut self) {
            self.events.push("release_d3d9_overlays_and_caches");
        }
        fn shutdown_screenshot(&mut self, _: Duration) -> bool {
            self.events.push("shutdown_screenshot");
            self.screenshot_drained
        }
        fn clear_d3d9_device(&mut self) {
            self.events.push("clear_d3d9_device");
        }
        fn release_unicode_d3d9(&mut self) -> usize {
            self.events.push("release_unicode_d3d9");
            self.leftover_pages
        }
        fn detach_window_input(&mut self) {
            self.events.push("detach_window_input");
        }
        fn drain_sound(&mut self, _: Duration) -> bool {
            self.events.push("drain_sound");
            self.sound_drained
        }
        fn drain_speed_shutdown(&mut self, _: eu4_harmony_core_speed::DrainLimits) -> eu4_harmony_core_speed::DrainReport {
            self.events.push("drain_speed_shutdown");
            eu4_harmony_core_speed::DrainReport {
                ui_textures_drained: self.ui_textures_drained,
                background_saves_drained: self.saves_drained,
                watchers_stopped: self.watchers_stopped,
            }
        }
        fn drain_telemetry(&mut self, _: Duration) -> bool {
            self.events.push("drain_telemetry");
            self.telemetry_drained
        }
        fn write_report(&mut self) {
            self.events.push("write_report");
        }
        fn checkpoint_logs(&mut self) {
            self.events.push("checkpoint_logs");
        }
        fn record_log(&mut self, line: String) {
            self.logs.push(line);
        }
    }

    #[test]
    fn full_three_stage_shutdown_enforces_order_and_reports_timings() {
        let mut coord = ShutdownCoordinator::new();
        let mut targets = MockTargets::new(Instant::now());
        targets.leftover_pages = 3;

        coord.on_eos_before(&mut targets);
        targets.advance(10);
        coord.on_eos_after(&mut targets);

        targets.advance(20);
        coord.on_context_owner_before(&mut targets);
        targets.advance(120);
        coord.on_context_owner_after(&mut targets);

        targets.advance(35);
        coord.on_physfs_deinit_before(&mut targets);
        targets.advance(15);
        coord.on_physfs_deinit_after(&mut targets);

        assert_eq!(
            targets.events,
            [
                "stop_simulation",
                "begin_sound_shutdown",
                "begin_speed_shutdown",
                "begin_telemetry_shutdown",
                "release_d3d9_overlays_and_caches",
                "shutdown_screenshot",
                "clear_d3d9_device",
                "release_unicode_d3d9",
                "detach_window_input",
                "begin_sound_shutdown",
                "drain_sound",
                "drain_speed_shutdown",
                "drain_telemetry",
                "write_report",
                "checkpoint_logs",
            ]
        );
        assert!(targets.logs.iter().any(|l| l.contains("3 font page(s)")));
        assert!(targets.logs.iter().any(|l| l.contains("EOS_Shutdown finished in 10.0 ms")));
        assert!(targets.logs.iter().any(|l| l.contains("CContextOwner::~CContextOwner (audio + POPS) finished in 120.0 ms")));
        assert!(targets.logs.iter().any(|l| l.contains("SteamAPI_Shutdown + token teardown finished in 35.0 ms")));
        assert!(targets.logs.iter().any(|l| l.contains("2 directory watcher(s) stopped")));
        assert!(targets.logs.iter().any(|l| l.contains("PHYSFS_deinit finished in 15.0 ms (total shutdown 200.0 ms)")));
    }

    #[test]
    fn partial_shutdown_without_eos_drains_workers_and_checkpoints_logs() {
        let mut coord = ShutdownCoordinator::new();
        let mut targets = MockTargets::new(Instant::now());

        coord.on_physfs_deinit_before(&mut targets);
        targets.advance(12);
        coord.on_physfs_deinit_after(&mut targets);

        assert_eq!(targets.events, ["drain_sound", "drain_speed_shutdown", "drain_telemetry", "write_report", "checkpoint_logs"]);
        assert!(!targets.logs.iter().any(|l| l.contains("SteamAPI_Shutdown")));
        assert!(targets.logs.iter().any(|l| l.contains("PHYSFS_deinit finished in 12.0 ms (total shutdown 12.0 ms)")));
    }

    #[test]
    fn drain_timeouts_warn_without_skipping_remaining_teardown_steps() {
        let mut coord = ShutdownCoordinator::new();
        let mut targets = MockTargets::new(Instant::now());
        targets.screenshot_drained = false;
        targets.sound_drained = false;
        targets.ui_textures_drained = false;
        targets.saves_drained = false;
        targets.telemetry_drained = false;

        coord.on_eos_before(&mut targets);
        coord.on_physfs_deinit_before(&mut targets);
        coord.on_physfs_deinit_after(&mut targets);

        assert!(targets.events.contains(&"detach_window_input"));
        assert!(targets.events.contains(&"drain_speed_shutdown"));
        assert!(targets.events.contains(&"drain_telemetry"));
        assert!(targets.events.contains(&"write_report"));
        assert!(targets.events.contains(&"checkpoint_logs"));
        assert!(targets.logs.iter().any(|l| l.contains("leaving locked surface intact")));
        assert!(targets.logs.iter().any(|l| l.contains("music PhysFS analysis did not finish")));
        assert!(targets.logs.iter().any(|l| l.contains("UI texture preload did not finish")));
        assert!(targets.logs.iter().any(|l| l.contains("background save compression did not finish")));
        assert!(targets.logs.iter().any(|l| l.contains("telemetry sampler did not finish")));
    }
}

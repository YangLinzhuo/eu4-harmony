//! EU4 Harmony core (`cdylib` composition root, `core/app/`). Loaded by the
//! `version.dll` proxy during process start (deferred past `DllMain` via the
//! host IAT so the Windows loader lock is released before
//! `eu4_harmony_bootstrap` runs, while remaining compatible with older proxies
//! that call it from `DllMain`). `eu4_harmony_bootstrap` checks the executable
//! and installs every dependency point, all or none
//! (ADR framework-succeeds-or-fails-as-a-whole). Everything that needs the
//! game's own setup (its file system, the user directory) waits for the game's
//! first `PHYSFS_init`, on the game thread. When startup fails nothing is
//! hooked; a thread of its own writes the report and tells the player.
//!
//! `app` is the root node of the core crate DAG: it depends on all 16 library
//! sub-crates under `core/` to assemble dependency points, register cross-crate
//! callbacks, drive startup, and coordinate safe points. No other crate may
//! depend on `app`.
#[macro_use]
extern crate eu4_harmony_core_base;

// Miri's Windows `std::alloc::System` over-aligned header wrapper conflicts
// with Stacked Borrows when wrapped by a custom `#[global_allocator]`; let
// Miri use its built-in allocator during UB checks.
#[cfg(not(miri))]
#[global_allocator]
static HEAP: eu4_harmony_core_base::heap::Counting = eu4_harmony_core_base::heap::Counting;

#[cfg(test)]
mod dag_test;
mod perf_bridge;
#[cfg(test)]
mod points_audit_test;
mod proxy;
mod safe_point;
mod shutdown;
mod speed_registry;
mod startup;
mod startup_failure;
mod this_build;

use eu4_harmony_core_base::{self as base, heap, icu, lang, log, notice, paths, report, settings};
use eu4_harmony_core_capabilities as capabilities;
use eu4_harmony_core_dev as dev;
use eu4_harmony_core_framework_ui as framework_ui;
use eu4_harmony_core_interface as interface;
use eu4_harmony_core_lua as lua;
use eu4_harmony_core_native::{self as native, baseline, memory, points};
use eu4_harmony_core_remote as remote;
use eu4_harmony_core_render as render;
use eu4_harmony_core_repairs as repairs;
use eu4_harmony_core_session as session;
use eu4_harmony_core_speed as speed;
use eu4_harmony_core_text as text;
use eu4_harmony_core_tweaks as tweaks;
use std::sync::{atomic::Ordering, OnceLock};
use windows_sys::Win32::System::{
    LibraryLoader::GetModuleHandleW,
    Threading::{GetCurrentProcess, TerminateProcess},
};

/// What startup installed, for the report.
static STARTUP: OnceLock<String> = OnceLock::new();

/// Wires every cross-module runtime hook once at bootstrap, grouped by role:
/// 1. Process/diagnostics providers and settings listeners.
/// 2. Game-hook entrypoints (IoC): native hook sites hand control up to `app`
///    and sibling domains (invoked outside the caller's internal locks).
/// 3. Lifecycle broadcasts: `sessions` notifies outside its state lock.
fn wire_all() {
    capabilities::game::diplomacy::on_diplomacy(eu4_harmony_core_script::diplomacy);
    // 1. Diagnostics, logging, report providers, and settings listeners.
    dev::install_probes();
    log::set_maintenance(lua::maintain_logs);
    report::set_providers(lua::timing_lines, native::speed_up::check_lines);
    settings::set_listener(|listener, current| match listener {
        settings::Listener::GameSpeed => tweaks::game_speed::configure(current.game_speeds()),
        settings::Listener::Achievements => tweaks::achievements::follow(current),
        settings::Listener::Sound => tweaks::sound::choose(current),
        settings::Listener::Drawing => render::drawing::set(current.frame_rate_limit),
        settings::Listener::CameraZoom => {
            tweaks::camera_zoom::configure(current.zoom_smoothing, current.zoom_step, current.zoom_in_center, current.zoom_out_center)
        }
        settings::Listener::ResponsiveUi => interface::responsive_ui::set_popup_clamping(current.clamp_popups),
    });
    settings::set_game_settings_saver(|saved| render::vsync::save_from_main_menu(saved.vsync));

    // 2. Game-hook entrypoints (IoC): startup, frame presentation, window input,
    //    safe frames, main menu, and host queries.
    native::physfs::set_init_hook(deferred_init);
    render::wire(render::RenderHooks {
        frame: render::FrameHooks {
            grow_font_pages: || {
                base::guarded("font pages", text::unicode::grow_pages);
                base::guarded("hd textures", render::hd_textures::sync_pending);
            },
            main_frame_done: || {
                base::guarded("safe point", safe_point::presented);
                base::guarded("text costs", text::unicode::log_costs_when_due);
            },
            overlay_before_present: before_any_present,
            before_reset: shutdown::release_d3d9_overlays_and_caches,
        },
        drawing: render::DrawingHooks {
            poll_save_data: session::saves::poll_live,
            prepare_scene: interface::window_ordering::prepare_scene,
            prepare_scene_for_wheel: interface::window_ordering::prepare_scene_for_wheel,
            hit_list_top_owner: interface::window_ordering::hit_list_top_owner,
            hit_list_any_owner_at: interface::window_ordering::hit_list_any_owner_at,
        },
        input: render::InputHooks { is_modal: framework_ui::modal, on_event: framework_ui::handle_input, on_wheel: tweaks::camera_zoom::before_sdl_wheel },
        early_sync: proxy::sync_once,
    });
    framework_ui::set_hooks(framework_ui::FrameworkUiHooks {
        request_restart: session::transition::request_restart,
        switch_peer_loader: |peer| {
            let outcome = proxy::switch_to_peer(peer)?;
            framework_ui::peer_loaders::clear_pending_prompt();
            if outcome == proxy::SwitchOutcome::ShutdownPending {
                log!("peer loaders: switched to {}; skipping restart because shutdown is in progress", peer.product_name);
                return Ok(());
            }
            let manual_notice = || base::notice::Message::new("EU4HARMONY_PEER_LOADER_RESTART_MANUAL").arg("LOADER", &peer.product_name);
            if let Err(e) = session::transition::request_restart_with_failure_notice("peer loader restart manual", manual_notice()) {
                log!("peer loaders: switched to {} but automatic restart failed: {e}", peer.product_name);
                base::notice::post("peer loader restart manual", base::notice::Repeat::Always, manual_notice());
            }
            Ok(())
        },
    });
    speed::set_hooks(speed::SpeedHooks {
        install_high_glyphs: text::unicode::install_preparsed_font_glyphs,
        verify_high_glyphs: text::unicode::verify_preparsed_font_glyphs,
        before_main_menu: || {
            base::guarded("font pages", text::unicode::drain_pending_own_pages);
            render::hd_textures::mark_dirty();
            base::guarded("hd textures", render::hd_textures::sync_pending);
        },
    });
    text::unicode::set_can_grow_inline(render::drawing::can_grow_font_page_inline);
    interface::set_hooks(interface::InterfaceHooks {
        mod_id: lua::mod_id,
        on_main_menu_frame: |frontend, show_corner| {
            base::guarded("font pages", text::unicode::grow_pages);
            base::guarded("hd textures", render::hd_textures::sync_pending);
            base::guarded("game settings vsync sync", render::vsync::flush_game_settings_save);
            text::unicode::log_once();
            safe_point::main_menu_frame(frontend);
            speed::on_main_menu_frame();
            if show_corner {
                framework_ui::main_menu_frame();
            }
        },
        pointer_over_framework_ui: framework_ui::pointer_over_ui,
        edit_box_tooltip: text::unicode::edit_box_view::merged_tooltip,
    });
    capabilities::set_hooks(capabilities::CapabilityHooks {
        on_safe_frame: safe_point::game_frame,
        reload_extension: |caller, args| {
            let r = lua::reload(caller, args)?;
            Ok(eu4_harmony_remote::extensions::Reloaded { session: r.session, lost: r.lost })
        },
        #[cfg(feature = "dev")]
        answer_memory: dev::answer_memory,
        #[cfg(feature = "dev")]
        answer_performance: dev::answer_performance,
        #[cfg(feature = "dev")]
        answer_framework_ui: framework_ui::answer_debug,
    });

    // 3. Lock-free lifecycle broadcasts.
    session::sessions::set_listener(|happening| {
        use session::sessions::Happening;
        match happening {
            Happening::Forgotten(_) => {
                speed::on_world_reset();
                capabilities::game::session_forgotten();
                capabilities::game::signals::session_forgotten();
                capabilities::game::map::reset_session();
            }
            Happening::Began(_) => {
                eu4_harmony_core_script::session_began(session::sessions::last_load_read());
                render::input::session_began();
            }
            Happening::Ended(session, end) => {
                if matches!(end, session::sessions::End::Return | session::sessions::End::NewGame) {
                    eu4_harmony_core_script::reset();
                }
                log!("session {session} ending ({end:?})");
                capabilities::game::signal_costs::log_session();
                safe_point::session_ended(end);
                capabilities::game::clear_lookup_caches();
                session::saves::clear_session();
                base::report::write();
                base::log::checkpoint();
            }
            Happening::CampaignChanges => {
                eu4_harmony_core_script::transition(true);
                render::drawing::quiesce_for_transition();
                perf_bridge::on_world_reset();
                speed::on_world_reset();
                capabilities::game::signals::load_begin();
                capabilities::game::orders::world_replaced();
                remote::campaign_changes();
            }
            Happening::WorldReset(world_ptr) => {
                eu4_harmony_core_script::transition(session::sessions::loading());
                capabilities::game::clear_lookup_caches();
                session::saves::clear_session();
                render::drawing::quiesce_for_transition();
                perf_bridge::on_world_reset();
                speed::on_world_reset();
                repairs::world_reset(&native::hooked_memory(), world_ptr);
                dev::world_reset();
            }
            Happening::FirstFrameAfterReset => {
                repairs::first_frame_after_reset(&native::hooked_memory());
                base::report::write();
            }
            Happening::ResetWithHistory => {
                eu4_harmony_core_script::reset();
                perf_bridge::on_world_reset();
                speed::on_world_reset();
                capabilities::game::signals::world_reset();
                capabilities::game::orders::world_replaced();
                repairs::after_history(&native::hooked_memory());
            }
            Happening::Restarting => {
                render::drawing::quiesce_for_transition();
                speed::wait_background_save();
                remote::restarting();
            }
        }
    });
    session::sessions::set_before_restart_spawn(|| {
        // `CApplication::Restart` destroys the SDL window before spawning the
        // replacement `eu4.exe`, so detach our subclass first and flush final
        // checkpoints before releasing log leases for the new process.
        perf_bridge::shutdown(true);
        let _ = render::window_input::detach();
        let _ = base::telemetry::shutdown(std::time::Duration::from_millis(500));
        base::report::write();
        base::report::close();
        base::log::checkpoint_for_shutdown();
        lua::close_logs();
        base::log::close();
    });
    session::saves::set_hooks(session::saves::SaveHooks {
        collect_save_data: lua::collect_save_data,
        join_parallel_save: speed::join_parallel_save,
        wait_background_save: speed::wait_background_save,
    });
    session::day::set_hooks(session::day::DayHooks {
        on_begin: |call| {
            capabilities::game::signals::day_begins();
            render::drawing::day_begins();
            perf_bridge::on_daily_begin(call.arg(0) as u64);
        },
        on_end: |call| {
            perf_bridge::on_daily_end(call.arg(0) as u64);
            session::transition::day_ran();
            if !call.faulted() {
                capabilities::game::time::day_passed(&call.memory(), render::drawing::cross_presentation_for_sim, render::drawing::has_deferred_events);
            }
            render::drawing::day_ends();
        },
    });
    session::transition::set_hooks(session::transition::TransitionHooks {
        before_transition: render::drawing::quiesce_for_transition,
        hold_present: render::present::hold,
        release_present: render::present::let_go,
        around_in_process_reset: repairs::around_in_process_reset,
        mode_before_load: capabilities::game::map::mode_before_load,
        restore_after_load: capabilities::game::map::restore_after_load,
    });
    debug_assert!(render::is_wired(), "render hooks must be wired during bootstrap");
}

unsafe fn before_any_present(device: Option<*mut std::ffi::c_void>, frame: Option<render::input::FrameSize>) {
    base::guarded("framework UI frame", || {
        if let Some(device) = device {
            // The framework UI is as large as the game's own, whatever its scale.
            let mem = native::memory();
            let scale = mem.and_then(native::objects::gui_scale).map_or(1.0, |(across, _)| across.clamp(0.5, 4.0));
            let in_game_menu = mem.is_some_and(session::sessions::in_game_menu_open);
            unsafe { framework_ui::frame(device, scale, in_game_menu, frame) }
        }
    });
}

fn start(m: memory::Memory, game_dir: &std::path::Path) -> std::result::Result<String, Failure> {
    let baseline = baseline::recognize(&m).map_err(|reason| Failure::mismatch(reason, startup_failure::FailureStage::Baseline))?;
    icu::load().map_err(|reason| {
        if icu::is_missing_system_icu(&reason) {
            Failure { reason, notice: Some(notice::Message::new("EU4HARMONY_STARTUP_OLD_WINDOWS")), outdated_proxy: false, triage: None }
        } else {
            Failure::from(reason)
        }
    })?;
    dev::load(&paths::core_dir()?)?;
    if dev::fail_startup() {
        return Err("fail-startup is on in dev.toml's [test-switches]".to_string().into());
    }
    let switches = dev::repair_switches();
    repairs::configure(repairs::Config {
        log_stats: switches.log_stats,
        check_repairs: switches.check_repairs,
        game_ends_dependencies: switches.game_ends_dependencies,
        game_shares_ai_draws: switches.game_shares_ai_draws,
    });
    let (game_paths, checked) = dev::speed_switches();
    let merged_game_paths = perf_bridge::merge_game_paths(game_paths, perf_bridge::coexist_game_paths(game_dir));
    speed_registry::init(&merged_game_paths, checked)?;
    dev::validate_speed_plan(native::speed_up::game_path(&render::drawing::SPEED_UP))?;
    points::register_checked(&this_build::declared());
    let installed = points::install(m, &this_build::installed(m)).map_err(|reason| Failure::mismatch(reason, startup_failure::FailureStage::Points))?;
    speed::on_after_install();
    dev::after_install();
    perf_bridge::init_after_harmony_install(game_dir, m.base);
    Ok(format!("baseline {baseline}: {} dependency points match; {} hooks, {} writes", installed.checked, installed.hooks, installed.writes))
}

/// Why the startup failed, for the report, and what the player is told.
struct Failure {
    reason: String,
    /// The notice, when it is not the startup failure notice with the reason.
    notice: Option<notice::Message>,
    /// Startup failed because the game folder's `version.dll` is older than
    /// `proxy::OLDEST`.
    outdated_proxy: bool,
    /// Which binary check failed, for cold-path triage on the failure thread.
    triage: Option<startup_failure::FailureStage>,
}

impl Failure {
    fn mismatch(reason: String, stage: startup_failure::FailureStage) -> Self {
        Self { reason, notice: None, outdated_proxy: false, triage: Some(stage) }
    }
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self { reason, notice: None, outdated_proxy: false, triage: None }
    }
}

fn bootstrap() -> std::result::Result<(), Failure> {
    init_runtime();
    base::mark_bootstrap();
    base::log_panics();
    wire_all();
    base::MAIN_THREAD.store(base::thread_id(), Ordering::Relaxed);
    let game_dir = paths::game_dir()?;
    // The log stays buffered until the user directory is known (deferred_init).
    log!("eu4-harmony core {}{} bootstrap in {}", paths::version_identity(), build(), game_dir.display());
    base::switches::read(cfg!(feature = "dev-test-games"));
    let found = proxy::interface(&game_dir);
    let game_dir_for_start = game_dir.clone();
    base::set_game_dir(game_dir);
    log!("proxy interface: {}", found.map_or_else(|| "no proxy in the game folder".to_string(), |i| i.to_string()));
    proxy::check(found).map_err(|reason| Failure {
        reason,
        notice: Some(notice::Message::new("EU4HARMONY_PROXY_OUTDATED")),
        outdated_proxy: true,
        triage: None,
    })?;
    let m = memory::Memory { base: unsafe { GetModuleHandleW(std::ptr::null()) } as usize };
    native::set_memory(m);
    let summary = start(m, &game_dir_for_start)?;
    base::power::opt_out_of_throttling();
    log!("startup: {summary}");
    log!("memory at startup: {}", heap::summary());
    let _ = STARTUP.set(summary);
    Ok(())
}

/// What this core is, after its version: its api, channel when known, and in a
/// developer build or test-games build what it is.
fn build() -> String {
    let mut parts = vec![format!("api {}", eu4_harmony_remote::API_VERSION)];
    if let Some(channel) = paths::channel_tag(paths::install_channel()) {
        parts.push(channel.to_string());
    }
    let meta = format!(" ({})", parts.join(", "));
    match build_label() {
        Some(label) => format!("{meta}, {label}"),
        None => meta,
    }
}

/// What this build is, appended after the version and API version in logs and
/// the startup report; `None` for a player build.
fn build_label() -> Option<&'static str> {
    #[cfg(feature = "dev")]
    return Some("developer build");
    #[cfg(all(feature = "dev-test-games", not(feature = "dev")))]
    return Some("test games' pipes");
    #[cfg(not(feature = "dev-test-games"))]
    return None;
}

/// Registers core-level build metadata with [`eu4_harmony_core_base`] at the
/// start of bootstrap: API version, `dev-test-games` broken-invariant panics,
/// and developer-only localisation texts.
fn init_runtime() {
    base::set_api_version(eu4_harmony_remote::API_VERSION);
    #[cfg(feature = "dev-test-games")]
    base::set_panic_on_broken_invariant(true);
    init_dev_loc();
}

/// Developer-only framework localisation sources (`dev` builds only).
#[cfg(feature = "dev")]
fn init_dev_loc() {
    base::loc::register_extra_framework_sources(&[
        include_str!("../../localisation/dev/eu4harmony_dev_l_english.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_french.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_german.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_spanish.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_simp_chinese.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_trad_chinese.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_japanese.yml"),
        include_str!("../../localisation/dev/eu4harmony_dev_l_korean.yml"),
    ]);
}

#[cfg(not(feature = "dev"))]
fn init_dev_loc() {}

/// The report's first lines: this core, and the game folder when it is known;
/// in a developer build, its tools' options.
fn report_header(game_dir: Option<&std::path::Path>) {
    report::line(format!("Harmony {}{}, started {}", paths::version_identity(), build(), log::now()));
    report::line(format!("run: {}, process {}", eu4_harmony_logging::run_id(), std::process::id()));
    if let Ok(path) = paths::core_file() {
        let metadata = path.metadata().ok();
        let bytes = metadata.as_ref().map_or(0, |m| m.len());
        let modified = metadata.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis());
        let identity = eu4_harmony_logging::redact(&format!("core image on disk: {} (bytes={bytes}, modified_unix_ms={modified})", path.display()));
        log::event(format_args!("{identity}"));
        report::line(identity);
    }
    if let Some(dir) = game_dir {
        report::line(format!("game: {}", dir.display()));
    }
    for line in dev::report_lines() {
        report::line(line);
    }
    for line in native::speed_up::report_lines() {
        report::line(line);
    }
    if let Some(line) = perf_bridge::status_line() {
        report::line(line);
    }
}

/// Chooses the blocking startup dialog's severity and localized message from
/// the startup failure state and cold-path diagnosis.
fn resolve_startup_dialog(
    reason: &str,
    told: Option<notice::Message>,
    updated_restart_failed: bool,
    diagnosis: Option<&startup_failure::Diagnosis>,
    has_triage: bool,
) -> (notice::Severity, notice::Message) {
    if updated_restart_failed {
        return (notice::Severity::Info, notice::Message::new("EU4HARMONY_PROXY_UPDATED_RESTART"));
    }
    if let Some(message) = told {
        return (notice::Severity::Warning, message);
    }
    if let Some(d) = diagnosis {
        return (notice::Severity::Warning, d.notice());
    }
    if has_triage {
        return (notice::Severity::Warning, notice::Message::new("EU4HARMONY_STARTUP_GAME_MISMATCH"));
    }
    // Keep the message box concise; the startup report holds every line.
    const SHOWN: usize = 8;
    let lines: Vec<&str> = reason.lines().collect();
    let detail = if lines.len() > SHOWN { format!("{}\n…", lines[..SHOWN].join("\n")) } else { reason.to_string() };
    (notice::Severity::Warning, notice::Message::new("EU4HARMONY_STARTUP_FAILED").arg("DETAIL", detail))
}

/// Startup failed and nothing was hooked: writes the log and report and tells
/// the player, from a thread of its own since the loader lock is held here.
/// A hidden start ends the game instead: without the framework it could be
/// neither used nor hidden.
fn fail_startup(reason: String, told: Option<notice::Message>, outdated_proxy: bool, triage: Option<startup_failure::FailureStage>) {
    let game_dir = base::game_dir().map(std::path::Path::to_path_buf);
    std::thread::spawn(move || {
        let (user_dir, user_dir_err) = match game_dir.as_deref() {
            Some(d) => match paths::user_dir(d) {
                Ok(dir) => (Some(dir), None),
                Err(e) => (None, Some(e)),
            },
            None => (None, None),
        };
        match &user_dir {
            Some(dir) => {
                base::open_logs(dir);
            }
            None => {
                base::open_fallback_log();
                if let Some(e) = user_dir_err {
                    log!("startup failure: user folder unavailable ({e}); using fallback log");
                }
            }
        }
        if let Some(dir) = &user_dir {
            lang::decide(dir, settings::read(dir).language);
        }
        let updated_restart_failed =
            outdated_proxy && game_dir.as_deref().is_some_and(|dir| proxy::sync_and_restart(dir, user_dir.as_deref()) == proxy::Outcome::UpdatedRestartFailed);
        let diagnosis = if !updated_restart_failed && told.is_none() {
            triage.zip(game_dir.as_deref()).and_then(|(stage, dir)| startup_failure::diagnose(dir, stage))
        } else {
            None
        };
        if let Some(d) = &diagnosis {
            log!("startup diagnosis: {}", d.summary());
        }
        report_header(game_dir.as_deref());
        if let Some(d) = &diagnosis {
            report::line(format!("diagnosis: {}", d.summary()));
        }
        report::line(format!("startup FAILED; nothing was hooked and no extension runs:\n{reason}"));
        report::write();
        if base::switches::unattended() {
            log!("startup failed in an unattended run, ending the game: {}", reason.replace('\n', "; "));
            unsafe { TerminateProcess(GetCurrentProcess(), 3) };
        }
        let (severity, message) = resolve_startup_dialog(&reason, told, updated_restart_failed, diagnosis.as_ref(), triage.is_some());
        notice::tell_and_wait(severity, &message);
    });
}

/// Runs once, on the game thread, from the first PhysFS call: discovers mods,
/// loads extensions (declaring window sprites and images), sets the splice
/// plan (`startup`), and hands the framework's in-memory files to PhysFS so
/// every successful `PHYSFS_init` mounts the same archive.
fn deferred_init() {
    startup::run(base::game_dir().map(std::path::Path::to_path_buf).unwrap_or_default(), STARTUP.get().map_or("?", String::as_str));
    let mut all = text::unicode::files();
    all.extend(interface::windows::files());
    native::physfs::set_framework_files(&all);
}

/// Called by the proxy from its DllMain (or deferred host IAT entry). Returns 0 on success.
///
/// Placed at the end of `.text` (`.text$zzz`) so every runtime code address in
/// `eu4_harmony_core.dll` precedes the sole exported code symbol: without a PDB
/// on player machines, `dbghelp.dll` (`SymFromAddr`) then reports
/// `(function-name not available)` rather than attributing unrelated frames to
/// an exported symbol plus a multi-megabyte offset.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text$zzz")]
pub extern "system" fn eu4_harmony_bootstrap() -> u32 {
    bootstrap_entry()
}

/// Entry point invoked by `eu4_harmony_bootstrap`. Returns 0 on success.
///
/// Kept out-of-line with non-unwinding `"system"` ABI so `eu4_harmony_bootstrap`
/// in `.text$zzz` stays a minimal tail trampoline without a `panic_cannot_unwind`
/// EH funclet trailing after it.
#[inline(never)]
extern "system" fn bootstrap_entry() -> u32 {
    match std::panic::catch_unwind(bootstrap) {
        Ok(Ok(())) => 0,
        Ok(Err(Failure { reason, notice, outdated_proxy, triage })) => {
            log!("startup failed: {reason}");
            fail_startup(reason, notice, outdated_proxy, triage);
            1
        }
        Err(_) => {
            log!("startup failed: panic");
            fail_startup("panic during startup".into(), None, false, None);
            2
        }
    }
}

#[cfg(test)]
mod cross_crate_tests {
    use super::init_dev_loc;
    use eu4_harmony_core_base::{loc, zip};
    use eu4_harmony_core_session::saves;
    use eu4_harmony_core_speed as speed;
    use eu4_harmony_core_text::wording::TEMPLATES;
    use eu4_harmony_loc::Language;
    use std::collections::BTreeSet;

    #[test]
    fn the_frameworks_reader_reads_what_was_compressed() {
        let gamestate: Vec<u8> = (0..2000).flat_map(|i| format!("province={i}\n{{\n\towner=\"FRA\"\n}}\n").into_bytes()).collect();
        let gamestate = [b"EU4txt\n".to_vec(), gamestate].concat();
        let files = [("meta", b"EU4txt\ndate=1444.11.11\n".to_vec()), ("gamestate", gamestate), ("ai", b"EU4txt\nai={ }\n".to_vec())];
        let entries: Vec<(zip::Entry, &[u8])> = files
            .iter()
            .map(|(n, d)| (zip::Entry { time: 0x6a2b, date: 0x5b64, attributes: 0x20, ..zip::Entry::stored(n.as_bytes(), d) }, d.as_slice()))
            .collect();
        let raw = zip::write(entries.iter().map(|(e, d)| (e, *d)));
        let packed = speed::compact_background_save(&raw).unwrap().unwrap();
        let dir = std::env::temp_dir().join(format!("eu4harmony-background-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.eu4");
        std::fs::write(&path, &packed).unwrap();
        let header = saves::file::read(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(header.date.is_some());
    }

    #[test]
    fn framework_texts_exist_in_every_language() {
        init_dev_loc();
        // The `$NAME$` values a text fills in, and its line breaks.
        let shape = |text: &str| (text.split('$').skip(1).step_by(2).map(str::to_string).collect::<BTreeSet<_>>(), text.matches("\\n").count());
        // Wording templates: only a language that orders things its own way
        // has them, and they may use only their own values.
        let template = |key: &str| TEMPLATES.iter().find(|(k, _)| *k == key).map(|(_, names)| *names);
        let required = |language| loc::framework_keys_in(language).into_iter().filter(|k| template(k).is_none()).collect::<BTreeSet<_>>();
        // The languages the framework has texts in; the others show English's.
        for language in Language::ALL.into_iter().filter(|l| !loc::framework_keys_in(*l).is_empty()) {
            assert_eq!(required(language), required(Language::English), "{language:?}");
            for key in loc::framework_keys_in(language).into_iter().filter(|k| k.starts_with("EU4HARMONY_DATE") || template(k).is_some()) {
                let allowed = template(key).unwrap_or_else(|| panic!("{key} is not a wording template"));
                let (names, _) = shape(loc::framework_raw_in(language, key).unwrap());
                assert!(names.iter().all(|n| allowed.contains(&n.as_str())), "{language:?} {key}: {names:?}");
            }
            for key in required(language) {
                let (text, english) = (loc::framework_raw(language, key).unwrap(), loc::framework_raw(Language::English, key).unwrap());
                assert_eq!(shape(text), shape(english), "{language:?} {key}");
                assert!(!text.replace("\\n", "").contains('\\'), "{language:?} {key} contains an unsupported backslash escape: {text}");
            }
            if matches!(language, Language::SimpChinese | Language::TradChinese) {
                for key in loc::framework_keys_in(language) {
                    let text = loc::framework_raw_in(language, key).unwrap();
                    assert!(
                        !text.chars().any(|c| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’')),
                        "{language:?} {key} uses single/double quotes instead of corner brackets 「」/『』: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn startup_dialog_resolution_covers_all_paths() {
        use super::{resolve_startup_dialog, startup_failure::Diagnosis};
        use eu4_harmony_core_base::notice::{Message, Severity};

        let (sev, msg) = resolve_startup_dialog("old proxy", Some(Message::new("EU4HARMONY_PROXY_OUTDATED")), true, None, false);
        assert_eq!((sev, msg.key()), (Severity::Info, "EU4HARMONY_PROXY_UPDATED_RESTART"));

        let (sev, msg) = resolve_startup_dialog("old proxy", Some(Message::new("EU4HARMONY_PROXY_OUTDATED")), false, None, false);
        assert_eq!((sev, msg.key()), (Severity::Warning, "EU4HARMONY_PROXY_OUTDATED"));

        let (sev, msg) = resolve_startup_dialog("no icu", Some(Message::new("EU4HARMONY_STARTUP_OLD_WINDOWS")), false, None, false);
        assert_eq!((sev, msg.key()), (Severity::Warning, "EU4HARMONY_STARTUP_OLD_WINDOWS"));

        let diagnosis = Diagnosis::WrongVersion { version: "1.36.2".into() };
        let (sev, msg) = resolve_startup_dialog("mismatch", None, false, Some(&diagnosis), true);
        assert_eq!((sev, msg.key()), (Severity::Warning, "EU4HARMONY_STARTUP_WRONG_VERSION"));

        let (sev, msg) = resolve_startup_dialog("mismatch", None, false, None, true);
        assert_eq!((sev, msg.key()), (Severity::Warning, "EU4HARMONY_STARTUP_GAME_MISMATCH"));

        let long_reason = (1..=10).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let (sev, msg) = resolve_startup_dialog(&long_reason, None, false, None, false);
        assert_eq!((sev, msg.key()), (Severity::Warning, "EU4HARMONY_STARTUP_FAILED"));
        let debug = format!("{msg:?}");
        assert!(debug.contains("line 8") && !debug.contains("line 9") && debug.contains('…'), "{debug}");
    }
}

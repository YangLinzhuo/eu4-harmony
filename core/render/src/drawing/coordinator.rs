//! Single-player frame-turn coordinator (`FrameTurnCoordinator`) for
//! off-main-thread simulation (ADR simulation-runs-off-the-main-thread).
//!
//! Unifies main-thread `MainWorldTurn` dispatch (`BusySkip`, `YieldWaitFallback`,
//! `YieldedInDay`, `Idle`), L1 presentation-turn pacing and camera-input routing,
//! re-entrant native hook decisions (`session_update`, `autosave_check`,
//! `frame_draws`, `icons::placed`), and lifecycle quiesce/shutdown cleanup in
//! one state machine directly composed with [`TwoThreadGate`]. Native memory
//! reads, game calls, Win32 deadline waits, and presentation staging sit behind
//! the private internal [`FrameHost`] seam so all high-risk fallback, pacing,
//! camera-routing, and two-thread handoff/quiesce paths are verified directly
//! through this module's interface.
use super::pacing::{DeadlineWake, ForwardedInput, FrameRateConfig, InputPacingPolicy, L2Request, MsgWakeMode, PaceOutcome, WaitPlan};
use super::sim::{MainWorldTurn, SimJob, TwoThreadGate};
use crate::input::ClientCursor;
use eu4_harmony_core_native::objects::{InGameIdler, World};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

/// Maximum time the OS main thread waits for a cooperative L2 yield on urgent
/// discrete input before falling back to a presentation-only L1 turn
/// (`YieldWaitFallback`).
const L2_YIELD_MAX_WAIT: Duration = Duration::from_millis(6);
/// Shorter best-effort wait budget for throttled bare-hover L2 refreshes so a
/// non-yielding simulation stretch never stalls L1 presentation.
const L2_HOVER_MAX_WAIT: Duration = Duration::from_millis(2);

/// Saved world flags while the OS main thread executes a yielded mid-day L2
/// frame (`0x8137c0(idler, 0)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MidDayYieldState {
    pub(super) world: Option<World>,
    pub(super) saved_rand: u8,
    pub(super) saved_daily: u8,
}

/// Snapshot of live GUI hover/focus/cursor state read under `WorldGate` at the
/// end of a full or L2 frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GuiHintsSnapshot {
    pub(super) blocks_wheel: bool,
    pub(super) edit_box_focused: bool,
    pub(super) cursor: Option<ClientCursor>,
}

/// Snapshot of native camera-blocking and pending event-list state read under
/// `PresentationLock` at the start of an L1 camera update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct L1CameraState {
    pub(super) camera_blocked: bool,
    pub(super) gui_blocks_wheel: bool,
    pub(super) edit_box_focused: bool,
    pub(super) has_wheel: bool,
    pub(super) has_arrow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnPhase {
    None,
    IdleFull { can_async: bool, staged_idler: Option<InGameIdler>, pending_autosave: bool, quiesced: bool },
    MidDayL2 { stage_only: bool, staged_idler: Option<InGameIdler>, yield_state: Option<MidDayYieldState> },
}

/// Decision returned to `autosave_check_hook` (`0x826bc0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutosaveCheckAction {
    /// Mid-day L2 frame: return immediately without clearing autosave flags so
    /// the save runs cleanly at the imminent day boundary.
    DeferMidDay,
    /// Unpaused single-player day-boundary frame: local autosave flags were
    /// cleared and offloaded for dispatch after `0x8137c0` returns.
    Offloaded,
    /// Run native `CInGameIdler::CheckAutoSave` inline.
    RunInline,
}

/// What to do with queued deferred main-thread calls after quiescing or
/// stopping the simulation thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeferredCleanup {
    /// Keep queued calls for a later frame (e.g. across a D3D9 device reset).
    Keep,
    /// Replay queued calls on the main thread and release mesh handles.
    Drain,
    /// Drop queued calls without replaying game UI callbacks (process shutdown)
    /// and release mesh handles.
    Discard,
}

/// Private internal seam isolating native game memory/calls, Win32 waits, and
/// D3D9 queries underneath [`FrameTurnCoordinator`]. In-process two-thread
/// synchronization lives directly on [`TwoThreadGate`] rather than behind this
/// seam.
pub(super) trait FrameHost {
    fn now(&self) -> Instant;
    fn staged_active(&self) -> bool;
    fn with_l1_learn_locks<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R;
    fn current_idler(&self) -> Option<InGameIdler>;
    fn crossing_held_back(&self) -> Option<usize>;
    fn display_refresh_rate(&self) -> u32;
    fn vsync_active(&self) -> bool;
    fn screenshot_active(&self) -> bool;
    fn wait_for_l1_deadline(&mut self, until: Instant, wake_mode: MsgWakeMode) -> DeadlineWake;
    fn coalesce_mouse_motion(&mut self, idler: InGameIdler);
    fn read_l1_camera_state(&self, idler: InGameIdler, can_live_hit_test: bool) -> Option<L1CameraState>;
    fn reset_camera_dt(&mut self);
    fn note_camera_step_unpresented(&mut self);
    fn run_camera_update_l1(&mut self, idler: InGameIdler, suppress_events: bool);
    fn draw_l1_staged(&mut self, current: Option<InGameIdler>, held: Option<usize>, draw_started: Instant) -> bool;
    fn note_l1_skipped(&mut self);
    fn replay_deferred(&mut self);
    fn world(&self) -> Option<World>;
    fn single_player_session(&self, idler: InGameIdler) -> Option<(usize, usize)>;
    fn is_game_paused(&self, idler: InGameIdler) -> bool;
    fn main_draws(&self) -> bool;
    fn same_live_world(&self, idler: InGameIdler, world_before: Option<World>, quiesced: bool) -> bool;
    fn prepared_idler(&self) -> Option<InGameIdler>;
    fn local_command_queue_nonempty(&self, session: usize) -> bool;
    fn enter_mid_day_flags(&mut self, world: Option<World>) -> MidDayYieldState;
    fn restore_mid_day_flags(&mut self, state: MidDayYieldState, for_quiesce: bool);
    fn restore_random_forbidden(&mut self, saved_rand: u8);
    fn run_ingame_frame(&mut self, idler: InGameIdler, is_normal: u8, likely_unpresented: bool);
    fn run_session_update_sync(&mut self, job: SimJob);
    fn poll_save_data(&mut self);
    fn run_autosave_sync(&mut self);
    fn read_gui_input_hints(&self) -> GuiHintsSnapshot;
    fn complete_prepared_full_frame(&mut self);
    fn draw_staged_full(&mut self, idler: InGameIdler, draw_started: Instant);
    fn cleanup_after_quiesce(&mut self, on_main: bool, deferred: DeferredCleanup);
}

/// Coordinates main-thread frame turns (L1, L2, and full day-boundary/paused),
/// L1 camera-input routing, frame-rate pacing, re-entrant hook decisions, and
/// lifecycle quiesce/shutdown cleanup.
pub(super) struct FrameTurnCoordinator {
    phase: Cell<TurnPhase>,
    drained_queue_last_turn: Cell<bool>,
    pacing: RefCell<InputPacingPolicy>,
}

struct ResetPhaseGuard<'a>(&'a Cell<TurnPhase>);

impl Drop for ResetPhaseGuard<'_> {
    fn drop(&mut self) {
        self.0.set(TurnPhase::None);
    }
}

impl FrameTurnCoordinator {
    pub(super) fn new(now: Instant) -> Self {
        Self { phase: Cell::new(TurnPhase::None), drained_queue_last_turn: Cell::new(false), pacing: RefCell::new(InputPacingPolicy::new(now)) }
    }

    /// Classifies one forwarded game-bound Win32 message and returns what
    /// cooperative mid-day L2 yield (if any) should be requested.
    pub(super) fn on_forwarded_input(&self, input: ForwardedInput) -> L2Request {
        self.pacing.borrow_mut().on_forwarded_input(input)
    }

    /// Top-level single-player main-thread frame turn entry (`0x8137c0`).
    /// Decides whether L1 presentation is available, acquires or skips
    /// `WorldGate`, and dispatches across all four `MainWorldTurn` paths.
    pub(super) fn run_main_turn(&self, gate: &TwoThreadGate, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler) {
        let can_l1 = host.staged_active() && !host.main_draws();
        let discrete_l2 = gate.take_l2_pending();
        let hover_l2 = gate.take_hover_l2_pending();
        let hover_only = !discrete_l2 && can_l1 && hover_l2;

        let turn = if discrete_l2 || !can_l1 {
            gate.begin_main_turn(true, can_l1.then_some(L2_YIELD_MAX_WAIT))
        } else if hover_l2 {
            gate.begin_hover_turn(L2_HOVER_MAX_WAIT)
        } else {
            gate.begin_main_turn(false, Some(L2_YIELD_MAX_WAIT))
        };

        match turn {
            MainWorldTurn::BusySkip => self.run_l1(gate, host, config, idler, false),
            MainWorldTurn::YieldWaitFallback => self.run_l1(gate, host, config, idler, true),
            MainWorldTurn::YieldedInDay => {
                let _pres = gate.acquire_presentation();
                self.run_l2_yielded(gate, host, config, idler, hover_only);
            }
            MainWorldTurn::Idle => {
                let _pres = gate.acquire_presentation();
                self.run_idle_full(gate, host, config, idler);
            }
        }
    }

    /// Runs one L1 presentation-only frame on the OS main thread while the
    /// simulation thread continues executing `CWorld::DailyUpdate` or an
    /// autosave undisturbed.
    fn run_l1(&self, gate: &TwoThreadGate, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler, skip_pacing: bool) {
        if !skip_pacing && matches!(self.pace_l1(gate, host, config), PaceOutcome::SkipDraw) {
            host.note_l1_skipped();
            return;
        }

        let draw_started = host.now();
        let (drew, held_back, bailed) = {
            let _pres = gate.acquire_presentation();
            host.with_l1_learn_locks(|host| {
                if !skip_pacing && (gate.has_l2_pending() || !gate.is_sim_busy()) {
                    host.note_l1_skipped();
                    return (false, false, true);
                }
                let current = host.current_idler();
                let held = host.crossing_held_back();
                let can_draw_l1 = current == Some(idler) && held.is_none() && host.staged_active() && !host.main_draws();
                if held.is_some() {
                    // Reset camera dt across a crossing hold-back so the next full
                    // frame never consumes a stale pre-hold-back timestamp.
                    host.reset_camera_dt();
                }
                if current == Some(idler) {
                    host.coalesce_mouse_motion(idler);
                    if let Some(state) = host.read_l1_camera_state(idler, can_draw_l1) {
                        if state.camera_blocked {
                            host.reset_camera_dt();
                        } else {
                            let wheel_for_gui = state.gui_blocks_wheel && state.has_wheel;
                            let arrow_for_edit = state.edit_box_focused && state.has_arrow;
                            let suppress_events = wheel_for_gui || arrow_for_edit;
                            if suppress_events {
                                gate.request_l2_input();
                            }
                            if !skip_pacing && (gate.has_l2_pending() || !gate.is_sim_busy()) {
                                host.note_l1_skipped();
                                return (false, false, true);
                            }
                            if can_draw_l1 {
                                host.run_camera_update_l1(idler, suppress_events);
                            }
                        }
                    }
                }
                let drew = host.draw_l1_staged(current, held, draw_started);
                (drew, held.is_some(), false)
            })
        };
        if bailed {
            return;
        }
        // Advance L1 pacing AFTER dropping presentation locks—even when held
        // back by a crossing—so the Above-Normal OS main thread paces cleanly
        // instead of spinning at 100% CPU against the simulation thread
        // (including under `FrameRateLimit::Unlimited`).
        if drew {
            self.note_presented(host, config, draw_started, false);
        } else if held_back {
            self.note_presented(host, config, draw_started, true);
        }
    }

    fn pace_l1(&self, gate: &TwoThreadGate, host: &mut impl FrameHost, config: &FrameRateConfig) -> PaceOutcome {
        let chosen = config.chosen_limit();
        let held_back = host.crossing_held_back().is_some();
        let (plan, perf_rate) =
            self.pacing.borrow_mut().plan_wait(chosen, host.now(), gate.is_sim_busy(), gate.has_l2_pending(), held_back, || host.display_refresh_rate());
        if let Some(rate) = perf_rate {
            config.set_target_rate(rate);
        }
        match plan {
            WaitPlan::SkipDraw => PaceOutcome::SkipDraw,
            WaitPlan::DrawNow => PaceOutcome::Draw,
            WaitPlan::Wait { until, wake_mode, capped_for_drag } => {
                let wake = host.wait_for_l1_deadline(until, wake_mode);
                self.pacing.borrow_mut().apply_wake(until, wake_mode, capped_for_drag, wake, gate.is_sim_busy(), gate.has_l2_pending())
            }
        }
    }

    fn note_presented(&self, host: &impl FrameHost, config: &FrameRateConfig, draw_started: Instant, held_back: bool) {
        let chosen = config.chosen_limit();
        if let Some(perf_rate) = self.pacing.borrow_mut().note_presented(chosen, draw_started, host.now(), held_back, || host.display_refresh_rate()) {
            config.set_target_rate(perf_rate);
        }
    }

    /// Plans a software wait after an idle normal application frame (main menu,
    /// paused, Speed 1–4 between days, or simulation on the main thread).
    pub(super) fn plan_idle_frame_wait(
        &self,
        config: &FrameRateConfig,
        now: Instant,
        vsync_active: bool,
        next_day_due: Option<Instant>,
        query_display: impl FnOnce() -> u32,
    ) -> Option<Instant> {
        self.pacing.borrow_mut().plan_idle_frame_wait(config.chosen_limit(), now, vsync_active, next_day_due, query_display)
    }

    fn refresh_hints(&self, host: &impl FrameHost) {
        let hints = host.read_gui_input_hints();
        self.pacing.borrow_mut().refresh_hints(hints.blocks_wheel, hints.edit_box_focused, hints.cursor, host.now());
    }

    /// Whether `session_update_hook` (`0x14ca360`) should skip inline execution
    /// on the OS main thread because the current idle turn expects async
    /// simulation-thread dispatch.
    pub(super) fn should_skip_session_update(&self) -> bool {
        matches!(self.phase.get(), TurnPhase::IdleFull { can_async: true, .. })
    }

    /// Whether `frame_draws` (`0x815919`) should stage the frame for concurrent
    /// drawing instead of drawing inline.
    pub(super) fn should_stage_draw(&self) -> bool {
        matches!(self.phase.get(), TurnPhase::IdleFull { can_async: true, .. } | TurnPhase::MidDayL2 { stage_only: true, .. })
    }

    /// Whether `icons::placed` should record map-icon placements for the
    /// upcoming L1 frames.
    pub(super) fn recording_icons(&self) -> bool {
        self.should_stage_draw()
    }

    /// Records that `frame_draws` staged `idler` for post-`WorldGate` drawing.
    pub(super) fn record_staged_draw(&self, idler: InGameIdler) {
        let next = match self.phase.get() {
            TurnPhase::IdleFull { can_async, pending_autosave, quiesced, .. } => {
                TurnPhase::IdleFull { can_async, staged_idler: Some(idler), pending_autosave, quiesced }
            }
            TurnPhase::MidDayL2 { stage_only, yield_state, .. } => TurnPhase::MidDayL2 { stage_only, staged_idler: Some(idler), yield_state },
            TurnPhase::None => TurnPhase::None,
        };
        self.phase.set(next);
    }

    /// Handles `autosave_check_hook` (`0x826bc0`) according to the active turn
    /// phase: defers mid-day L2 checks, offloads eligible local autosaves on
    /// unpaused single-player idle frames, and otherwise runs inline.
    pub(super) fn on_autosave_check(&self, try_offload: impl FnOnce() -> bool) -> AutosaveCheckAction {
        match self.phase.get() {
            TurnPhase::MidDayL2 { yield_state: Some(_), .. } => AutosaveCheckAction::DeferMidDay,
            TurnPhase::IdleFull { can_async: true, staged_idler, quiesced, .. } => {
                if try_offload() {
                    self.phase.set(TurnPhase::IdleFull { can_async: true, staged_idler, pending_autosave: true, quiesced });
                    AutosaveCheckAction::Offloaded
                } else {
                    AutosaveCheckAction::RunInline
                }
            }
            _ => AutosaveCheckAction::RunInline,
        }
    }

    /// Runs one mid-day L2 input/UI frame (`is_normal = 0`) while the
    /// simulation thread is parked at `0x769ea0`, releasing `WorldGate` before
    /// presenting so simulation resumes immediately without waiting for VSync.
    pub(super) fn run_l2_yielded(&self, gate: &TwoThreadGate, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler, hover_only: bool) {
        let world = host.world();
        let yield_state = host.enter_mid_day_flags(world);
        // Replay deferred calls with mid-day flags already in place.
        host.replay_deferred();

        let stage_only = !host.main_draws();
        let likely_unpresented =
            hover_only && stage_only && self.pacing.borrow().should_skip_hover_l2_draw(config.chosen_limit(), host.now(), host.screenshot_active());
        self.phase.set(TurnPhase::MidDayL2 { stage_only, staged_idler: None, yield_state: Some(yield_state) });
        let guard = ResetPhaseGuard(&self.phase);

        host.run_ingame_frame(idler, 0, likely_unpresented);

        let phase = self.phase.replace(TurnPhase::None);
        drop(guard);

        let TurnPhase::MidDayL2 { staged_idler, yield_state, .. } = phase else {
            return;
        };
        // If a nested lifecycle hook called `quiesce`, it already restored
        // world flags, let the simulation day finish back to `Idle`, and
        // cleared staged artifacts — do not touch the potentially replaced world.
        let Some(state) = yield_state else {
            return;
        };
        self.refresh_hints(host);
        host.restore_mid_day_flags(state, false);
        gate.end_main_turn(MainWorldTurn::YieldedInDay, None);

        if let Some(staged_idler) = staged_idler.filter(|&id| host.prepared_idler() == Some(id)) {
            let draw_started = host.now();
            let skip_draw = hover_only && self.pacing.borrow().should_skip_hover_l2_draw(config.chosen_limit(), draw_started, host.screenshot_active());
            if skip_draw {
                host.note_camera_step_unpresented();
            } else {
                host.draw_staged_full(staged_idler, draw_started);
                self.note_presented(host, config, draw_started, false);
            }
        }
    }

    /// Runs a full `is_normal = 1` frame while simulation is `Idle` (paused or
    /// at a day boundary). Dispatches queued `CSession::Update` or local
    /// autosave work to the simulation thread when running single-player, and
    /// falls back cleanly to synchronous execution if staging failed or the
    /// session paused mid-frame.
    pub(super) fn run_idle_full(&self, gate: &TwoThreadGate, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler) {
        host.replay_deferred();

        // Inside `0x8137c0`, `0x813fb5` (`CSession::Update`) runs BEFORE
        // `0x8152e5` (`CheckAutoSave`) and `0x815312` (`0x757ad0`, which posts
        // the next day's `DailyTick`). When the previous frame offloaded a
        // local autosave (or paused mid-frame), that `DailyTick` stays queued
        // while the autosave runs. Drain the pre-existing queue on the
        // simulation thread before entering `0x8137c0` again; otherwise
        // `0x757ad0` would enqueue a second `DailyTick` onto the non-empty
        // queue and `CSession::Update` would advance two days in one call,
        // skipping an intermediate main-thread safe frame.
        if !host.main_draws() && !host.is_game_paused(idler) {
            if let Some((app, session)) = host.single_player_session(idler) {
                if host.local_command_queue_nonempty(session) && !self.drained_queue_last_turn.get() {
                    self.drained_queue_last_turn.set(true);
                    gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app, session, run_autosave: false, run_session_update: true }));
                    return;
                }
            }
        }
        self.drained_queue_last_turn.set(false);

        let world_before = host.world();
        let can_async = host.single_player_session(idler).is_some() && !host.is_game_paused(idler) && !host.main_draws();
        let likely_unpresented = can_async
            && self
                .pacing
                .borrow_mut()
                .should_skip_full_draw(config.chosen_limit(), host.now(), host.vsync_active(), host.screenshot_active(), || host.display_refresh_rate());

        self.phase.set(TurnPhase::IdleFull { can_async, staged_idler: None, pending_autosave: false, quiesced: false });
        let guard = ResetPhaseGuard(&self.phase);

        host.run_ingame_frame(idler, 1, likely_unpresented);

        let phase = self.phase.replace(TurnPhase::None);
        drop(guard);

        let (staged_idler, pending_autosave, frame_quiesced) = match phase {
            TurnPhase::IdleFull { staged_idler, pending_autosave, quiesced, .. } => (staged_idler, pending_autosave, quiesced),
            _ => (None, false, true),
        };
        let live_world = host.same_live_world(idler, world_before, frame_quiesced);
        let drawable_idler = staged_idler.filter(|&id| live_world && host.prepared_idler() == Some(id));
        let can_draw_staged = drawable_idler.is_some();

        // If `orig(idler, 1)` skipped inline `CSession::Update` expecting async
        // staging, but `frame_draws` fell back inline (e.g. `prepare` error),
        // run any queued session work synchronously so simulation never stalls.
        if can_async && staged_idler.is_none() && live_world && !host.is_game_paused(idler) {
            if let Some((app, session)) = host.single_player_session(idler) {
                if host.local_command_queue_nonempty(session) {
                    host.run_session_update_sync(SimJob { app, session, run_autosave: false, run_session_update: true });
                }
            }
        }

        // Re-check single-player/pause/quit state after `0x8137c0`. Never
        // bundle a local autosave with the next day's `CSession::Update` so a
        // pause pressed during the save stops cleanly before advancing.
        let dispatch = if can_async && can_draw_staged && !host.is_game_paused(idler) {
            host.single_player_session(idler).and_then(|(app, session)| {
                if pending_autosave {
                    host.poll_save_data();
                    Some(SimJob { app, session, run_autosave: true, run_session_update: false })
                } else if host.local_command_queue_nonempty(session) {
                    Some(SimJob { app, session, run_autosave: false, run_session_update: true })
                } else {
                    None
                }
            })
        } else {
            None
        };

        if pending_autosave && dispatch.is_none() && live_world {
            host.run_autosave_sync();
        }

        if live_world {
            self.refresh_hints(host);
        }
        if can_draw_staged {
            host.complete_prepared_full_frame();
        }

        let paused = host.is_game_paused(idler);
        gate.end_main_turn(MainWorldTurn::Idle, dispatch);

        if let Some(staged_idler) = drawable_idler {
            let draw_started = host.now();
            let skip_draw = !paused
                && self
                    .pacing
                    .borrow_mut()
                    .should_skip_full_draw(config.chosen_limit(), draw_started, host.vsync_active(), host.screenshot_active(), || host.display_refresh_rate());
            if skip_draw {
                host.note_camera_step_unpresented();
            } else {
                host.draw_staged_full(staged_idler, draw_started);
                self.note_presented(host, config, draw_started, false);
            }
        }
    }

    /// Quiesces the simulation thread back to `Idle` and clears staged
    /// presentation artifacts before world-replacing transitions, idler
    /// switches, device resets, or shutdown.
    pub(super) fn quiesce(&self, gate: &TwoThreadGate, host: &mut impl FrameHost, on_main: bool, drain_deferred: bool) {
        let mut taken_yield = None;
        if on_main {
            self.drained_queue_last_turn.set(false);
            match self.phase.get() {
                TurnPhase::MidDayL2 { stage_only, yield_state, .. } => {
                    taken_yield = yield_state;
                    self.phase.set(TurnPhase::MidDayL2 { stage_only, staged_idler: None, yield_state: None });
                }
                TurnPhase::IdleFull { can_async, pending_autosave, .. } => {
                    self.phase.set(TurnPhase::IdleFull { can_async, staged_idler: None, pending_autosave, quiesced: true });
                }
                TurnPhase::None => {}
            }
        }
        if let Some(state) = taken_yield {
            host.restore_mid_day_flags(state, true);
        }
        gate.quiesce(on_main);
        if let Some(state) = taken_yield {
            host.restore_random_forbidden(state.saved_rand);
        }
        if on_main {
            self.pacing.borrow_mut().clear();
        }
        host.cleanup_after_quiesce(on_main, if drain_deferred { DeferredCleanup::Drain } else { DeferredCleanup::Keep });
    }

    /// Runs the unified post-stop cleanup after shutdown has stopped and
    /// joined the simulation thread.
    pub(super) fn finish_stop(&self, host: &mut impl FrameHost, on_main: bool) {
        if on_main {
            self.drained_queue_last_turn.set(false);
            match self.phase.get() {
                TurnPhase::IdleFull { can_async, pending_autosave, .. } => {
                    self.phase.set(TurnPhase::IdleFull { can_async, staged_idler: None, pending_autosave, quiesced: true });
                }
                TurnPhase::MidDayL2 { stage_only, .. } => {
                    self.phase.set(TurnPhase::MidDayL2 { stage_only, staged_idler: None, yield_state: None });
                }
                TurnPhase::None => {}
            }
            self.pacing.borrow_mut().clear();
        }
        host.cleanup_after_quiesce(on_main, DeferredCleanup::Discard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_base::settings::FrameRateLimit;
    use std::sync::Arc;
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;

    fn test_idler() -> InGameIdler {
        InGameIdler::from_addr(0x900).unwrap()
    }

    fn test_world() -> World {
        World::from_addr(0x1000).unwrap()
    }

    struct MockHost<'a> {
        gate: &'a TwoThreadGate,
        turn: &'a FrameTurnCoordinator,
        clock: Instant,
        staged_active: bool,
        current_idler: Option<InGameIdler>,
        crossing_held: Option<usize>,
        display_hz: u32,
        vsync_active: bool,
        screenshot_active: bool,
        display_queries: Cell<usize>,
        l1_locks_held: Cell<bool>,
        wait_result: DeadlineWake,
        wait_calls: Vec<(Instant, MsgWakeMode)>,
        camera_state: Option<L1CameraState>,
        camera_state_reads: Cell<usize>,
        last_live_hit_test: Cell<Option<bool>>,
        camera_suppress_calls: Vec<bool>,
        l1_draw_succeeds: bool,
        world: Option<World>,
        session: Option<(usize, usize)>,
        paused_before: bool,
        paused_after: Option<bool>,
        main_draws: bool,
        queue_before_frame: bool,
        queue_nonempty: bool,
        stage_succeeds: bool,
        trigger_autosave: bool,
        quiesce_inside_frame: bool,
        prepared: Option<InGameIdler>,
        hints: GuiHintsSnapshot,
        likely_unpresented_calls: Vec<bool>,
        coalesce_calls: usize,
        events: Vec<&'static str>,
    }

    impl<'a> MockHost<'a> {
        fn new(gate: &'a TwoThreadGate, turn: &'a FrameTurnCoordinator, clock: Instant) -> Self {
            Self {
                gate,
                turn,
                clock,
                staged_active: true,
                current_idler: Some(test_idler()),
                crossing_held: None,
                display_hz: 60,
                vsync_active: true,
                screenshot_active: false,
                display_queries: Cell::new(0),
                l1_locks_held: Cell::new(false),
                wait_result: DeadlineWake::Reached,
                wait_calls: Vec::new(),
                camera_state: Some(L1CameraState {
                    camera_blocked: false,
                    gui_blocks_wheel: false,
                    edit_box_focused: false,
                    has_wheel: false,
                    has_arrow: false,
                }),
                camera_state_reads: Cell::new(0),
                last_live_hit_test: Cell::new(None),
                camera_suppress_calls: Vec::new(),
                l1_draw_succeeds: true,
                world: Some(test_world()),
                session: Some((0x10, 0x20)),
                paused_before: false,
                paused_after: None,
                main_draws: false,
                queue_before_frame: false,
                queue_nonempty: true,
                stage_succeeds: true,
                trigger_autosave: false,
                quiesce_inside_frame: false,
                prepared: None,
                hints: GuiHintsSnapshot { blocks_wheel: false, edit_box_focused: false, cursor: Some(ClientCursor::new(100, 100)) },
                likely_unpresented_calls: Vec::new(),
                coalesce_calls: 0,
                events: Vec::new(),
            }
        }
    }

    impl FrameHost for MockHost<'_> {
        fn now(&self) -> Instant {
            self.clock
        }
        fn staged_active(&self) -> bool {
            self.staged_active
        }
        fn with_l1_learn_locks<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
            assert!(self.gate.main_holds_presentation(), "PresentationLock must be held during L1");
            self.events.push("acquire_l1_locks");
            self.l1_locks_held.set(true);
            let r = f(self);
            self.l1_locks_held.set(false);
            self.events.push("release_l1_locks");
            r
        }
        fn current_idler(&self) -> Option<InGameIdler> {
            self.current_idler
        }
        fn crossing_held_back(&self) -> Option<usize> {
            self.crossing_held
        }
        fn display_refresh_rate(&self) -> u32 {
            assert!(!self.l1_locks_held.get(), "display_refresh_rate must never be queried while holding L1 presentation locks");
            self.display_queries.set(self.display_queries.get() + 1);
            self.display_hz
        }
        fn vsync_active(&self) -> bool {
            self.vsync_active
        }
        fn screenshot_active(&self) -> bool {
            self.screenshot_active
        }
        fn wait_for_l1_deadline(&mut self, until: Instant, wake_mode: MsgWakeMode) -> DeadlineWake {
            self.wait_calls.push((until, wake_mode));
            self.events.push("wait_l1_deadline");
            self.wait_result
        }
        fn coalesce_mouse_motion(&mut self, _: InGameIdler) {
            self.coalesce_calls += 1;
        }
        fn read_l1_camera_state(&self, _: InGameIdler, can_live_hit_test: bool) -> Option<L1CameraState> {
            self.camera_state_reads.set(self.camera_state_reads.get() + 1);
            self.last_live_hit_test.set(Some(can_live_hit_test));
            self.camera_state
        }
        fn reset_camera_dt(&mut self) {
            self.events.push("reset_camera_dt");
        }
        fn note_camera_step_unpresented(&mut self) {
            self.events.push("note_camera_step_unpresented");
        }
        fn run_camera_update_l1(&mut self, _: InGameIdler, suppress_events: bool) {
            self.camera_suppress_calls.push(suppress_events);
            self.events.push(if suppress_events { "camera_l1_suppressed" } else { "camera_l1" });
        }
        fn draw_l1_staged(&mut self, _: Option<InGameIdler>, held: Option<usize>, _: Instant) -> bool {
            if self.l1_draw_succeeds && held.is_none() {
                self.events.push("draw_l1");
                true
            } else {
                self.events.push("skip_l1_held");
                false
            }
        }
        fn note_l1_skipped(&mut self) {}
        fn replay_deferred(&mut self) {
            self.events.push("replay_deferred");
        }
        fn world(&self) -> Option<World> {
            self.world
        }
        fn single_player_session(&self, _: InGameIdler) -> Option<(usize, usize)> {
            self.session
        }
        fn is_game_paused(&self, _: InGameIdler) -> bool {
            self.paused_before
        }
        fn main_draws(&self) -> bool {
            self.main_draws
        }
        fn same_live_world(&self, _: InGameIdler, world_before: Option<World>, quiesced: bool) -> bool {
            !quiesced && world_before.is_some() && self.world == world_before
        }
        fn prepared_idler(&self) -> Option<InGameIdler> {
            self.prepared
        }
        fn local_command_queue_nonempty(&self, _: usize) -> bool {
            self.queue_before_frame
        }
        fn enter_mid_day_flags(&mut self, world: Option<World>) -> MidDayYieldState {
            self.events.push("enter_mid_day_flags");
            MidDayYieldState { world, saved_rand: 0, saved_daily: 1 }
        }
        fn restore_mid_day_flags(&mut self, _: MidDayYieldState, for_quiesce: bool) {
            self.events.push(if for_quiesce { "restore_mid_day_quiesce" } else { "restore_mid_day_resume" });
        }
        fn restore_random_forbidden(&mut self, _: u8) {
            self.events.push("restore_random_forbidden");
        }
        fn run_ingame_frame(&mut self, idler: InGameIdler, is_normal: u8, likely_unpresented: bool) {
            self.likely_unpresented_calls.push(likely_unpresented);
            self.events.push(if is_normal == 1 { "orig_full" } else { "orig_l2" });
            if is_normal == 1 && self.turn.should_skip_session_update() {
                self.events.push("skipped_session_update");
            }
            if is_normal == 1 {
                self.queue_before_frame = self.queue_nonempty;
            }
            if self.trigger_autosave {
                match self.turn.on_autosave_check(|| true) {
                    AutosaveCheckAction::DeferMidDay => self.events.push("autosave_deferred_mid_day"),
                    AutosaveCheckAction::Offloaded => self.events.push("autosave_offloaded"),
                    AutosaveCheckAction::RunInline => self.events.push("autosave_inline"),
                }
            }
            if self.quiesce_inside_frame {
                self.turn.quiesce(self.gate, self, true, true);
                return;
            }
            if let Some(p) = self.paused_after {
                self.paused_before = p;
            }
            if self.turn.should_stage_draw() && self.stage_succeeds {
                self.prepared = Some(idler);
                self.turn.record_staged_draw(idler);
                self.events.push("staged");
            } else {
                self.prepared = None;
                self.events.push("inline_draw");
            }
        }
        fn run_session_update_sync(&mut self, _: SimJob) {
            self.events.push("session_update_sync");
        }
        fn poll_save_data(&mut self) {
            self.events.push("poll_save_data");
        }
        fn run_autosave_sync(&mut self) {
            self.events.push("autosave_sync_fallback");
        }
        fn read_gui_input_hints(&self) -> GuiHintsSnapshot {
            self.hints
        }
        fn complete_prepared_full_frame(&mut self) {
            self.events.push("complete_prepared_full_frame");
        }
        fn draw_staged_full(&mut self, _: InGameIdler, _: Instant) {
            self.events.push("draw_staged_full");
        }
        fn cleanup_after_quiesce(&mut self, _: bool, deferred: DeferredCleanup) {
            self.prepared = None;
            self.events.push(match deferred {
                DeferredCleanup::Keep => "cleanup_after_quiesce_keep",
                DeferredCleanup::Drain => "cleanup_after_quiesce",
                DeferredCleanup::Discard => "cleanup_after_quiesce_discard",
            });
        }
    }

    fn config(limit: FrameRateLimit, display_hz: u32) -> FrameRateConfig {
        let cfg = FrameRateConfig::new();
        cfg.set_limit(limit, display_hz);
        cfg
    }

    /// Drives a real [`TwoThreadGate`] into the `Running` phase (holding a live
    /// simulation job) and returns the taken job.
    fn enter_sim_busy(gate: &TwoThreadGate) -> SimJob {
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        let job = SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true };
        gate.end_main_turn(MainWorldTurn::Idle, Some(job));
        assert_eq!(gate.sim_take_job(), Some(job));
        assert!(gate.is_sim_busy());
        job
    }

    /// Drains any job dispatched onto a real [`TwoThreadGate`] and returns it.
    fn drain_dispatched(gate: &TwoThreadGate) -> Option<SimJob> {
        if !gate.is_sim_busy() {
            return None;
        }
        let job = gate.sim_take_job()?;
        gate.sim_finish_job();
        Some(job)
    }

    #[test]
    fn idle_full_turn_stages_dispatches_session_update_and_draws_concurrently() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&gate, &turn, t0);
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(drain_dispatched(&gate), Some(SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true }));
        assert_eq!(host.events, ["replay_deferred", "orig_full", "skipped_session_update", "staged", "complete_prepared_full_frame", "draw_staged_full"]);
        assert!(!turn.should_skip_session_update());
        assert!(!turn.recording_icons());
        assert!(!gate.main_holds_presentation());
    }

    #[test]
    fn idle_full_turn_runs_skipped_session_update_synchronously_when_staging_fails() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&gate, &turn, t0);
        host.stage_succeeds = false;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(!gate.is_sim_busy());
        assert_eq!(host.events, ["replay_deferred", "orig_full", "skipped_session_update", "inline_draw", "session_update_sync"]);
    }

    #[test]
    fn idle_full_turn_offloads_local_autosave_without_bundling_and_falls_back_on_pause() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&gate, &turn, t0);
        host.trigger_autosave = true;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(drain_dispatched(&gate), Some(SimJob { app: 0x10, session: 0x20, run_autosave: true, run_session_update: false }));
        assert!(host.events.contains(&"autosave_offloaded"));
        assert!(host.events.contains(&"poll_save_data"));
        assert!(!host.events.contains(&"autosave_sync_fallback"));

        let mut paused_host = MockHost::new(&gate, &turn, t0);
        paused_host.trigger_autosave = true;
        paused_host.paused_after = Some(true);
        turn.run_main_turn(&gate, &mut paused_host, &cfg, test_idler());
        assert!(!gate.is_sim_busy());
        assert!(paused_host.events.contains(&"autosave_offloaded"));
        assert!(paused_host.events.contains(&"autosave_sync_fallback"));
    }

    #[test]
    fn idle_full_turn_drains_preexisting_queue_before_running_next_ingame_frame() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&gate, &turn, t0);
        host.trigger_autosave = true;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(drain_dispatched(&gate), Some(SimJob { app: 0x10, session: 0x20, run_autosave: true, run_session_update: false }));
        assert!(host.queue_before_frame);

        host.trigger_autosave = false;
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(drain_dispatched(&gate), Some(SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true }));
        assert_eq!(host.events, ["replay_deferred"]);

        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(host.events.contains(&"orig_full"));
        let _ = drain_dispatched(&gate);
    }

    #[test]
    fn l2_yielded_turn_defers_autosave_and_handles_nested_quiesce_across_real_two_thread_gate() {
        let t0 = Instant::now();
        let gate = Arc::new(TwoThreadGate::new());
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);

        // 1. Live two-thread mid-day yield: simulation parks at `sim_frame_check`,
        //    main thread runs L2 turn (`is_normal = 0`), defers autosave, releases
        //    WorldGate, and simulation finishes the day cleanly.
        let sim_gate = Arc::clone(&gate);
        let main_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sim_done = Arc::clone(&main_done);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let sim_thread = std::thread::spawn(move || {
            let _job = sim_gate.sim_take_job().unwrap();
            entered_tx.send(()).unwrap();
            while !sim_done.load(std::sync::atomic::Ordering::Acquire) {
                sim_gate.sim_frame_check();
                std::thread::yield_now();
            }
            sim_gate.sim_finish_job();
        });
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true }));
        entered_rx.recv().unwrap();
        gate.request_l2_input();

        let mut host = MockHost::new(&gate, &turn, t0);
        host.staged_active = false;
        host.trigger_autosave = true;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        main_done.store(true, std::sync::atomic::Ordering::Release);
        sim_thread.join().unwrap();
        assert_eq!(
            host.events,
            ["enter_mid_day_flags", "replay_deferred", "orig_l2", "autosave_deferred_mid_day", "staged", "restore_mid_day_resume", "draw_staged_full"]
        );
        assert!(!gate.is_sim_busy());

        // 2. Live nested quiesce inside mid-day L2: coordinator restores flags,
        //    suspends PresentationLock while waking simulation to finish the day,
        //    restores random-forbidden, and runs quiesce cleanup without touching
        //    the replaced world afterwards.
        let sim_gate2 = Arc::clone(&gate);
        let saw_quiesce = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sim_saw_quiesce = Arc::clone(&saw_quiesce);
        let (entered2_tx, entered2_rx) = std::sync::mpsc::channel();
        let sim_thread2 = std::thread::spawn(move || {
            let _job = sim_gate2.sim_take_job().unwrap();
            entered2_tx.send(()).unwrap();
            let _ = sim_gate2.take_yield_stats();
            while !sim_saw_quiesce.load(std::sync::atomic::Ordering::Acquire) {
                sim_gate2.sim_frame_check();
                if sim_gate2.take_yield_stats().0 > 0 {
                    // Main thread entered `YieldedInDay` and then woke us via
                    // nested `quiesce()` — finish the day back to `Idle`.
                    break;
                }
                std::thread::yield_now();
            }
            sim_gate2.sim_finish_job();
        });
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true }));
        entered2_rx.recv().unwrap();
        gate.request_l2_input();

        let mut quiesced_host = MockHost::new(&gate, &turn, t0);
        quiesced_host.staged_active = false;
        quiesced_host.quiesce_inside_frame = true;
        turn.run_main_turn(&gate, &mut quiesced_host, &cfg, test_idler());
        saw_quiesce.store(true, std::sync::atomic::Ordering::Release);
        sim_thread2.join().unwrap();
        assert_eq!(
            quiesced_host.events,
            ["enter_mid_day_flags", "replay_deferred", "orig_l2", "restore_mid_day_quiesce", "restore_random_forbidden", "cleanup_after_quiesce"]
        );
        assert!(!gate.is_sim_busy());
        assert!(!gate.main_holds_presentation());
    }

    #[test]
    fn l1_unlimited_held_back_by_crossing_paces_at_display_refresh_after_releasing_locks() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Unlimited, 144);
        enter_sim_busy(&gate);

        let mut host = MockHost::new(&gate, &turn, t0);
        host.display_hz = 100;
        host.crossing_held = Some(7);

        // Turn 1: held back -> resets camera dt, skips camera advance and draw,
        // drops L1 presentation locks, and advances pacing under display refresh
        // even when limit is Unlimited.
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(host.wait_calls.is_empty());
        assert_eq!(host.display_queries.get(), 1);
        assert_eq!(host.last_live_hit_test.get(), Some(false));
        assert_eq!(host.events, ["acquire_l1_locks", "reset_camera_dt", "skip_l1_held", "release_l1_locks"]);
        assert!(host.camera_suppress_calls.is_empty(), "held-back L1 turn must not advance camera invisibly");

        // Turn 2 (1 ms later, still held back): must sleep interruptibly until the 10 ms display deadline.
        host.events.clear();
        host.clock = t0 + Duration::from_millis(1);
        host.wait_result = DeadlineWake::MessageArrived;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.wait_calls.len(), 1);
        assert_eq!(host.wait_calls[0].0, t0 + Duration::from_millis(10));
        assert_eq!(host.wait_calls[0].1, MsgWakeMode::AllInput);
        assert!(!host.events.contains(&"acquire_l1_locks"), "MessageArrived wake must skip draw immediately");

        // Turn 3 (2 s later, display refresh cache expired): refreshes display rate outside locks.
        host.events.clear();
        host.wait_calls.clear();
        host.clock = t0 + Duration::from_secs(2);
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.display_queries.get(), 2);
        assert_eq!(host.events, ["acquire_l1_locks", "reset_camera_dt", "skip_l1_held", "release_l1_locks"]);

        gate.sim_finish_job();
    }

    #[test]
    fn busy_skip_bails_before_camera_when_l2_arrives_and_hover_uses_short_wait() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        enter_sim_busy(&gate);

        // BusySkip with pending GUI wheel escalates to L2 on real gate and bails BEFORE stepping camera.
        let mut host = MockHost::new(&gate, &turn, t0);
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: true, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(gate.has_l2_pending(), "GUI wheel escalation must latch real l2_pending");
        assert_eq!(host.events, ["acquire_l1_locks", "release_l1_locks"]);
        assert!(host.camera_suppress_calls.is_empty(), "bailing L1 turn must not step camera");

        // Next turn sees latched l2_pending -> times out into real YieldWaitFallback,
        // skips initial pacing, keeps l2_pending latched, and draws L1 with suppressed events.
        let mut fallback = MockHost::new(&gate, &turn, t0);
        fallback.camera_state = host.camera_state;
        turn.run_main_turn(&gate, &mut fallback, &cfg, test_idler());
        assert!(gate.has_l2_pending());
        assert!(fallback.wait_calls.is_empty());
        assert_eq!(fallback.events, ["acquire_l1_locks", "camera_l1_suppressed", "draw_l1", "release_l1_locks"]);
        let _ = gate.take_l2_pending();

        // Best-effort hover L2 uses the shorter L2_HOVER_MAX_WAIT budget and
        // falls back cleanly to paced BusySkip without re-latching l2_pending.
        gate.request_hover_l2();
        let mut hover = MockHost::new(&gate, &turn, t0);
        turn.run_main_turn(&gate, &mut hover, &cfg, test_idler());
        assert!(!gate.has_l2_pending());
        assert!(!gate.take_hover_l2_pending());

        gate.sim_finish_job();
    }

    #[test]
    fn l1_camera_routing_resets_dt_when_blocked_and_escalates_gui_wheel_and_edit_arrows_to_l2() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Unlimited, 60);
        enter_sim_busy(&gate);

        // 1. Blocked camera still coalesces queued mouse motion, resets dt,
        //    and skips camera_update_l1.
        let mut host = MockHost::new(&gate, &turn, t0);
        host.camera_state = Some(L1CameraState { camera_blocked: true, gui_blocks_wheel: false, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.coalesce_calls, 1, "L1 must coalesce motion even when camera is blocked");
        assert!(host.events.contains(&"reset_camera_dt"));
        assert!(host.camera_suppress_calls.is_empty());

        // 2. Finish sim day, run Idle turn to refresh hints at (100, 100), move cursor >= 4 px, then send wheel:
        //    - When live hit-test says cursor is still on open map (`gui_blocks_wheel == false`),
        //      BusySkip zooms immediately on L1 without requesting L2.
        gate.sim_finish_job();
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        // Idle turn dispatched a new SimJob; take it so gate is running again.
        assert!(gate.sim_take_job().is_some());
        assert_eq!(
            turn.on_forwarded_input(ForwardedInput {
                message: WM_MOUSEMOVE,
                wparam: 0,
                lparam: (100 << 16) | 120,
                wheel_cursor: None,
                prepared_active: true,
                sim_can_yield: true,
                now: t0,
            }),
            L2Request::None
        );
        host.events.clear();
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: false, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.last_live_hit_test.get(), Some(true));
        assert_eq!(host.camera_suppress_calls, [false]);
        assert!(!gate.has_l2_pending());
        assert!(host.events.contains(&"draw_l1"));

        // 3. When live hit-test detects a wheel-blocking GUI element:
        //    - BusySkip requests L2 and bails immediately without moving camera or drawing L1;
        //    - Next turn (YieldWaitFallback) suppresses camera events and still draws L1.
        host.events.clear();
        host.camera_suppress_calls.clear();
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: true, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(gate.has_l2_pending());
        assert!(host.camera_suppress_calls.is_empty(), "BusySkip bailing for GUI wheel must not step camera");
        assert!(!host.events.contains(&"draw_l1"));

        host.events.clear();
        host.camera_suppress_calls.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.camera_suppress_calls, [true]);
        assert!(gate.has_l2_pending());
        assert!(host.events.contains(&"draw_l1"));

        // 4. Held-back crossing with pending wheel resets camera dt and escalates to L2 without stepping camera.
        let _ = gate.take_l2_pending();
        host.events.clear();
        host.camera_suppress_calls.clear();
        host.crossing_held = Some(0x1234);
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: true, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.last_live_hit_test.get(), Some(false));
        assert!(host.events.contains(&"reset_camera_dt"));
        assert!(gate.has_l2_pending());
        assert!(host.camera_suppress_calls.is_empty());

        // 5. Arrow key with focused edit box suppresses camera events and latches L2 on YieldWaitFallback.
        host.crossing_held = None;
        host.events.clear();
        host.camera_suppress_calls.clear();
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: false, edit_box_focused: true, has_wheel: false, has_arrow: true });
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.camera_suppress_calls, [true]);
        assert!(gate.has_l2_pending());

        gate.sim_finish_job();
    }

    #[test]
    fn main_turn_without_staged_frame_waits_for_world_and_runs_idle_turn() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Display, 120);
        let mut host = MockHost::new(&gate, &turn, t0);
        host.staged_active = false;

        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(host.events.contains(&"orig_full"));
        assert!(!gate.main_holds_presentation());
        let _ = drain_dispatched(&gate);
    }

    #[test]
    fn finish_stop_discards_deferred_queue_instead_of_replaying_ui() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let mut host = MockHost::new(&gate, &turn, t0);
        turn.finish_stop(&mut host, true);
        assert_eq!(host.events, ["cleanup_after_quiesce_discard"]);
    }

    #[test]
    fn idle_full_skips_redundant_gpu_draw_during_fast_days_without_throttling_dispatch() {
        let t0 = Instant::now();
        let gate = TwoThreadGate::new();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 144);
        let mut host = MockHost::new(&gate, &turn, t0);
        host.vsync_active = false;
        host.display_hz = 144;

        // First day boundary draws and advances next_l1 by 1/60 s (~16.67 ms).
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(drain_dispatched(&gate).is_some());
        assert!(host.events.contains(&"draw_staged_full"));

        // Second day finishes 3 ms later (< 16.67 ms): dispatches next day and
        // completes safe point, skips redundant GPU draw, and records the
        // camera step as unpresented so the upcoming L1 frame does not double-step.
        host.clock = t0 + Duration::from_millis(3);
        host.queue_before_frame = false;
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(drain_dispatched(&gate).is_some());
        assert!(host.events.contains(&"complete_prepared_full_frame"));
        assert!(!host.events.contains(&"draw_staged_full"));
        assert!(host.events.contains(&"note_camera_step_unpresented"));

        // Active screenshot forces presenting even before the deadline.
        host.clock = t0 + Duration::from_millis(6);
        host.queue_before_frame = false;
        host.screenshot_active = true;
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(drain_dispatched(&gate).is_some());
        assert!(host.events.contains(&"draw_staged_full"));

        // Pausing forces presenting immediately even before the deadline.
        host.clock = t0 + Duration::from_millis(9);
        host.queue_before_frame = false;
        host.screenshot_active = false;
        host.paused_after = Some(true);
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(!gate.is_sim_busy());
        assert!(host.events.contains(&"draw_staged_full"));
    }

    #[test]
    fn hover_only_l2_defers_gpu_draw_before_next_l1_while_discrete_l2_presents_immediately() {
        let t0 = Instant::now();
        let gate = Arc::new(TwoThreadGate::new());
        let turn = FrameTurnCoordinator::new(t0);
        // Default `Display` + hardware VSync (120 Hz -> 8.33 ms interval).
        let cfg = config(FrameRateLimit::Display, 120);

        let sim_gate = Arc::clone(&gate);
        let sim_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sim_stop_bg = Arc::clone(&sim_stop);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let sim_thread = std::thread::spawn(move || {
            let _job = sim_gate.sim_take_job().unwrap();
            entered_tx.send(()).unwrap();
            while !sim_stop_bg.load(std::sync::atomic::Ordering::Acquire) {
                sim_gate.sim_frame_check();
                std::thread::yield_now();
            }
            sim_gate.sim_finish_job();
        });

        // Initial Idle turn presents at t0, advancing `next_l1` to t0 + 8.33 ms
        // and dispatching the simulation day.
        let mut host = MockHost::new(&gate, &turn, t0);
        host.display_hz = 120;
        host.vsync_active = true;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(host.events.contains(&"draw_staged_full"));
        entered_rx.recv().unwrap();

        // 1. Hover-only L2 at t0 + 3 ms (< 8.33 ms): stages the refreshed hover
        //    scene with `likely_unpresented = true`, releases WorldGate, skips
        //    redundant GPU presentation, and records the camera step as unpresented.
        gate.request_hover_l2();
        host.clock = t0 + Duration::from_millis(3);
        host.events.clear();
        host.likely_unpresented_calls.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.likely_unpresented_calls, [true]);
        assert!(host.events.contains(&"orig_l2"));
        assert!(host.events.contains(&"staged"));
        assert!(!host.events.contains(&"draw_staged_full"), "hover-only L2 before next_l1 must defer GPU present");
        assert!(host.events.contains(&"note_camera_step_unpresented"));

        // 1b. Following L1 turn before `next_l1` paces until `t0 + 8.33 ms` and
        //     presents the newly staged hover scene cleanly.
        host.clock = t0 + Duration::from_millis(4);
        host.events.clear();
        host.wait_calls.clear();
        host.wait_result = DeadlineWake::Reached;
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.wait_calls.len(), 1);
        assert!(host.events.contains(&"draw_l1"));

        // 2. Both discrete L2 and hover L2 pending simultaneously before next_l1:
        //    discrete takes precedence (`hover_only == false`) and presents immediately.
        gate.request_l2_input();
        gate.request_hover_l2();
        host.clock = t0 + Duration::from_millis(6);
        host.events.clear();
        host.likely_unpresented_calls.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.likely_unpresented_calls, [false]);
        assert!(host.events.contains(&"orig_l2"));
        assert!(host.events.contains(&"draw_staged_full"), "discrete + hover L2 must present immediately");
        assert!(!host.events.contains(&"note_camera_step_unpresented"));

        // 3. Screenshot active or Unlimited cap forces hover-only L2 to present immediately.
        gate.request_hover_l2();
        host.clock = t0 + Duration::from_millis(8);
        host.screenshot_active = true;
        host.events.clear();
        host.likely_unpresented_calls.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert_eq!(host.likely_unpresented_calls, [false]);
        assert!(host.events.contains(&"draw_staged_full"), "screenshot must force immediate hover L2 present");
        host.screenshot_active = false;

        let unlimited_cfg = config(FrameRateLimit::Unlimited, 120);
        gate.request_hover_l2();
        host.clock = t0 + Duration::from_millis(9);
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &unlimited_cfg, test_idler());
        assert!(host.events.contains(&"draw_staged_full"), "Unlimited must present hover L2 immediately");

        // 4. Hover-only L2 once `next_l1` is reached (t0 + 20 ms): presents normally.
        //    Re-anchor `next_l1` under Display first, then advance past it.
        gate.request_hover_l2();
        host.clock = t0 + Duration::from_millis(20);
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(host.events.contains(&"draw_staged_full"), "hover-only L2 at/after next_l1 must present");
        assert!(!host.events.contains(&"note_camera_step_unpresented"));

        // 5. Hover-only L2 skips at t0 + 23 ms, then sim finishes the day at
        //    t0 + 24 ms: under Display + VSync, IdleFull presents immediately.
        gate.request_hover_l2();
        host.clock = t0 + Duration::from_millis(23);
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(!host.events.contains(&"draw_staged_full"));
        assert!(host.events.contains(&"note_camera_step_unpresented"));

        sim_stop.store(true, std::sync::atomic::Ordering::Release);
        sim_thread.join().unwrap();

        host.clock = t0 + Duration::from_millis(24);
        host.queue_before_frame = false;
        host.queue_nonempty = false;
        host.events.clear();
        turn.run_main_turn(&gate, &mut host, &cfg, test_idler());
        assert!(host.events.contains(&"orig_full"));
        assert!(host.events.contains(&"draw_staged_full"), "Display + VSync IdleFull presents after skipped hover L2");
    }
}
